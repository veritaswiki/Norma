use crate::blob_tile_postings::{BlobTilePosting, BlobTilePostingsIndex, BlobTileRecord};

const NBT1_MAGIC: [u8; 4] = *b"NBT1";
const NBT1_VERSION: u16 = 1;
const NBT1_HEADER_LEN: usize = 64;

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_u64(buf: &mut Vec<u8>, v: u64) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn read_u16(bytes: &[u8], off: &mut usize) -> Option<u16> {
    let sl = bytes.get(*off..off.checked_add(2)?)?;
    *off += 2;
    Some(u16::from_le_bytes([sl[0], sl[1]]))
}

fn read_u32(bytes: &[u8], off: &mut usize) -> Option<u32> {
    let sl = bytes.get(*off..off.checked_add(4)?)?;
    *off += 4;
    Some(u32::from_le_bytes([sl[0], sl[1], sl[2], sl[3]]))
}

fn read_u64(bytes: &[u8], off: &mut usize) -> Option<u64> {
    let sl = bytes.get(*off..off.checked_add(8)?)?;
    *off += 8;
    Some(u64::from_le_bytes([
        sl[0], sl[1], sl[2], sl[3], sl[4], sl[5], sl[6], sl[7],
    ]))
}

pub(crate) fn encode_nbt1(idx: &BlobTilePostingsIndex) -> Vec<u8> {
    let mut payload = Vec::with_capacity(
        idx.tiles.len().saturating_mul(20)
            + idx.term_index.len().saturating_mul(16)
            + idx.postings.len().saturating_mul(8)
            + 256,
    );
    for bid in &idx.blob_ids {
        let b = bid.as_bytes();
        push_u32(&mut payload, u32::try_from(b.len()).unwrap_or(0));
        payload.extend_from_slice(b);
    }
    for t in &idx.tiles {
        push_u32(&mut payload, t.blob_idx);
        push_u32(&mut payload, t.doc_id);
        push_u16(&mut payload, t.tile_idx);
        push_u16(&mut payload, t.token_len);
        push_u32(&mut payload, t.byte_start);
        push_u32(&mut payload, t.byte_end);
    }
    for &(h, off, len) in &idx.term_index {
        push_u64(&mut payload, h);
        push_u32(&mut payload, off);
        push_u32(&mut payload, len);
    }
    for p in &idx.postings {
        push_u32(&mut payload, p.tile_global_idx);
        push_u16(&mut payload, p.tf);
        push_u16(&mut payload, 0);
    }
    let digest = blake3::hash(&payload);
    let mut out = Vec::with_capacity(NBT1_HEADER_LEN + payload.len());
    out.extend_from_slice(&NBT1_MAGIC);
    push_u16(&mut out, NBT1_VERSION);
    push_u16(&mut out, 0);
    push_u64(&mut out, idx.blob_sig);
    push_u32(&mut out, u32::try_from(idx.blob_ids.len()).unwrap_or(0));
    push_u32(&mut out, u32::try_from(idx.tiles.len()).unwrap_or(0));
    push_u32(&mut out, u32::try_from(idx.term_index.len()).unwrap_or(0));
    push_u32(&mut out, u32::try_from(idx.postings.len()).unwrap_or(0));
    out.extend_from_slice(digest.as_bytes());
    out.extend_from_slice(&payload);
    out
}

pub(crate) fn decode_nbt1(bytes: &[u8]) -> Option<BlobTilePostingsIndex> {
    if bytes.len() < NBT1_HEADER_LEN {
        return None;
    }
    if bytes.get(0..4)? != NBT1_MAGIC {
        return None;
    }
    let mut off = 4usize;
    let ver = read_u16(bytes, &mut off)?;
    let _flags = read_u16(bytes, &mut off)?;
    if ver != NBT1_VERSION {
        return None;
    }
    let blob_sig = read_u64(bytes, &mut off)?;
    let blob_count = read_u32(bytes, &mut off)? as usize;
    let tile_count = read_u32(bytes, &mut off)? as usize;
    let term_count = read_u32(bytes, &mut off)? as usize;
    let post_count = read_u32(bytes, &mut off)? as usize;
    let expected_hash = bytes.get(off..off + 32)?;
    off += 32;
    let payload = bytes.get(off..)?;
    if blake3::hash(payload).as_bytes() != expected_hash {
        return None;
    }

    let mut p = 0usize;
    let mut blob_ids = Vec::with_capacity(blob_count);
    for _ in 0..blob_count {
        let blen = read_u32(payload, &mut p)? as usize;
        let raw = payload.get(p..p.checked_add(blen)?)?;
        p += blen;
        blob_ids.push(std::str::from_utf8(raw).ok()?.to_owned());
    }
    let mut tiles = Vec::with_capacity(tile_count);
    let mut total_toks: u64 = 0;
    for _ in 0..tile_count {
        let blob_idx = read_u32(payload, &mut p)?;
        let doc_id = read_u32(payload, &mut p)?;
        let tile_idx = read_u16(payload, &mut p)?;
        let token_len = read_u16(payload, &mut p)?.max(1);
        let byte_start = read_u32(payload, &mut p)?;
        let byte_end = read_u32(payload, &mut p)?;
        total_toks = total_toks.saturating_add(u64::from(token_len));
        tiles.push(BlobTileRecord {
            blob_idx,
            doc_id,
            tile_idx,
            token_len,
            byte_start,
            byte_end,
        });
    }
    let mut term_index = Vec::with_capacity(term_count);
    for _ in 0..term_count {
        let h = read_u64(payload, &mut p)?;
        let start = read_u32(payload, &mut p)?;
        let len = read_u32(payload, &mut p)?;
        term_index.push((h, start, len));
    }
    let mut postings = Vec::with_capacity(post_count);
    for _ in 0..post_count {
        let tile_global_idx = read_u32(payload, &mut p)?;
        let tf = read_u16(payload, &mut p)?;
        let _pad = read_u16(payload, &mut p)?;
        postings.push(BlobTilePosting {
            tile_global_idx,
            tf,
        });
    }
    let avg_tile_tokens = if tiles.is_empty() {
        1.0
    } else {
        (total_toks as f32) / (tiles.len() as f32)
    };
    Some(BlobTilePostingsIndex {
        blob_sig,
        blob_ids,
        tiles,
        term_index,
        postings,
        avg_tile_tokens,
    })
}
