use crate::error::{EngineError, EngineResult};

pub const NMG1_MAGIC: [u8; 4] = *b"NMG1";
pub const PAGE_MAGIC: [u8; 4] = *b"NMGP";
pub const NMG1_VERSION: u16 = 1;
pub const PAGE_SIZE: usize = 4096;
pub const RECORD_ALIGN: usize = 16;
pub const HEADER_SIZE: usize = 80;
pub const PAGE_HEADER_SIZE: usize = 48;

#[repr(u16)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionTag {
    SymTable = 1,
    HyperEdgeCsr = 2,
    Postings = 3,
    BlobPack = 4,
    WalFrame = 5,
}

impl SectionTag {
    pub fn from_u16(raw: u16) -> EngineResult<Self> {
        match raw {
            1 => Ok(Self::SymTable),
            2 => Ok(Self::HyperEdgeCsr),
            3 => Ok(Self::Postings),
            4 => Ok(Self::BlobPack),
            5 => Ok(Self::WalFrame),
            other => Err(EngineError::InvalidSectionTag(other)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nmg1Header {
    pub version: u16,
    pub flags: u16,
    pub page_count: u32,
    pub sym_offset: u64,
    pub csr_offset: u64,
    pub postings_offset: u64,
    pub blob_offset: u64,
    pub root_hash: [u8; 32],
}

impl Nmg1Header {
    pub fn encode(&self) -> [u8; HEADER_SIZE] {
        let mut out = [0u8; HEADER_SIZE];
        let mut cursor = 0usize;
        let version_bytes = self.version.to_le_bytes();
        let flags_bytes = self.flags.to_le_bytes();
        let page_count_bytes = self.page_count.to_le_bytes();
        let reserved_bytes = 0u32.to_le_bytes();
        let sym_bytes = self.sym_offset.to_le_bytes();
        let csr_bytes = self.csr_offset.to_le_bytes();
        let postings_bytes = self.postings_offset.to_le_bytes();
        let blob_bytes = self.blob_offset.to_le_bytes();
        let chunks: [&[u8]; 10] = [
            &NMG1_MAGIC,
            &version_bytes,
            &flags_bytes,
            &page_count_bytes,
            &reserved_bytes,
            &sym_bytes,
            &csr_bytes,
            &postings_bytes,
            &blob_bytes,
            &self.root_hash,
        ];
        for chunk in chunks {
            if let Some(end) = cursor.checked_add(chunk.len())
                && let Some(slot) = out.get_mut(cursor..end)
            {
                slot.copy_from_slice(chunk);
                cursor = end;
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> EngineResult<Self> {
        if bytes.len() < HEADER_SIZE {
            return Err(EngineError::TruncatedInput {
                expected: HEADER_SIZE,
                actual: bytes.len(),
            });
        }
        let magic = read_fixed::<4>(bytes, 0)?;
        if magic != NMG1_MAGIC {
            return Err(EngineError::InvalidMagic(magic));
        }
        let version = read_u16_le(bytes, 4)?;
        if version != NMG1_VERSION {
            return Err(EngineError::UnsupportedVersion(version));
        }
        let flags = read_u16_le(bytes, 6)?;
        let page_count = read_u32_le(bytes, 8)?;
        let sym_offset = read_u64_le(bytes, 16)?;
        let csr_offset = read_u64_le(bytes, 24)?;
        let postings_offset = read_u64_le(bytes, 32)?;
        let blob_offset = read_u64_le(bytes, 40)?;
        let root_hash = read_array32(bytes, 48)?;
        Ok(Self {
            version,
            flags,
            page_count,
            sym_offset,
            csr_offset,
            postings_offset,
            blob_offset,
            root_hash,
        })
    }
}

pub fn align_up(value: usize, align: usize) -> EngineResult<usize> {
    if align == 0 {
        return Err(EngineError::UnalignedOffset {
            offset: value,
            align,
        });
    }
    let rem = value % align;
    if rem == 0 {
        Ok(value)
    } else {
        let pad = align - rem;
        value
            .checked_add(pad)
            .ok_or(EngineError::CapacityOverflow("align_up"))
    }
}

pub fn is_aligned(value: usize, align: usize) -> bool {
    align != 0 && value.is_multiple_of(align)
}

pub fn pad_to_align(buf: &mut Vec<u8>, align: usize) -> EngineResult<()> {
    let target = align_up(buf.len(), align)?;
    let pad = target.saturating_sub(buf.len());
    if pad > 0 {
        buf.try_reserve(pad)
            .map_err(|_| EngineError::CapacityOverflow("pad_to_align"))?;
        buf.resize(target, 0);
    }
    Ok(())
}

pub fn encode_page(section: SectionTag, page_id: u32, payload: &[u8]) -> EngineResult<Vec<u8>> {
    let payload_len = u32::try_from(payload.len())
        .map_err(|_| EngineError::CapacityOverflow("page payload_len"))?;
    let raw_len = PAGE_HEADER_SIZE
        .checked_add(payload.len())
        .ok_or(EngineError::CapacityOverflow("page raw_len"))?;
    let total_len = align_up(raw_len, PAGE_SIZE)?;
    let hash = blake3::hash(payload);
    let mut out = Vec::new();
    out.try_reserve_exact(total_len)
        .map_err(|_| EngineError::CapacityOverflow("encode_page"))?;
    out.extend_from_slice(&PAGE_MAGIC);
    out.extend_from_slice(&(section as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&page_id.to_le_bytes());
    out.extend_from_slice(&payload_len.to_le_bytes());
    out.extend_from_slice(hash.as_bytes());
    out.extend_from_slice(payload);
    out.resize(total_len, 0);
    Ok(out)
}

pub fn decode_page(bytes: &[u8]) -> EngineResult<(SectionTag, u32, &[u8], usize)> {
    if bytes.len() < PAGE_SIZE {
        return Err(EngineError::TruncatedInput {
            expected: PAGE_SIZE,
            actual: bytes.len(),
        });
    }
    let magic = read_fixed::<4>(bytes, 0)?;
    if magic != PAGE_MAGIC {
        return Err(EngineError::InvalidMagic(magic));
    }
    let section = SectionTag::from_u16(read_u16_le(bytes, 4)?)?;
    let page_id = read_u32_le(bytes, 8)?;
    let payload_len_u32 = read_u32_le(bytes, 12)?;
    let payload_len = usize::try_from(payload_len_u32)
        .map_err(|_| EngineError::CapacityOverflow("page payload_len"))?;
    let stored_hash = read_array32(bytes, 16)?;
    let payload_end = PAGE_HEADER_SIZE
        .checked_add(payload_len)
        .ok_or(EngineError::CapacityOverflow("page payload_end"))?;
    let total_padded_len = align_up(payload_end, PAGE_SIZE)?;
    if bytes.len() < total_padded_len {
        return Err(EngineError::TruncatedInput {
            expected: total_padded_len,
            actual: bytes.len(),
        });
    }
    let payload = bytes
        .get(PAGE_HEADER_SIZE..payload_end)
        .ok_or(EngineError::TruncatedInput {
            expected: payload_end,
            actual: bytes.len(),
        })?;
    let computed_hash = blake3::hash(payload);
    if computed_hash.as_bytes() != &stored_hash {
        return Err(EngineError::CorruptChecksum { page_id });
    }
    Ok((section, page_id, payload, total_padded_len))
}

fn read_fixed<const N: usize>(bytes: &[u8], offset: usize) -> EngineResult<[u8; N]> {
    let end = offset
        .checked_add(N)
        .ok_or(EngineError::CapacityOverflow("read offset"))?;
    let slice = bytes.get(offset..end).ok_or(EngineError::TruncatedInput {
        expected: end,
        actual: bytes.len(),
    })?;
    <[u8; N]>::try_from(slice).map_err(|_| EngineError::TruncatedInput {
        expected: end,
        actual: bytes.len(),
    })
}

pub fn read_u16_le(bytes: &[u8], offset: usize) -> EngineResult<u16> {
    Ok(u16::from_le_bytes(read_fixed::<2>(bytes, offset)?))
}

pub fn read_u32_le(bytes: &[u8], offset: usize) -> EngineResult<u32> {
    Ok(u32::from_le_bytes(read_fixed::<4>(bytes, offset)?))
}

pub fn read_u64_le(bytes: &[u8], offset: usize) -> EngineResult<u64> {
    Ok(u64::from_le_bytes(read_fixed::<8>(bytes, offset)?))
}

pub fn read_f32_le(bytes: &[u8], offset: usize) -> EngineResult<f32> {
    Ok(f32::from_le_bytes(read_fixed::<4>(bytes, offset)?))
}

pub fn read_array32(bytes: &[u8], offset: usize) -> EngineResult<[u8; 32]> {
    read_fixed::<32>(bytes, offset)
}
