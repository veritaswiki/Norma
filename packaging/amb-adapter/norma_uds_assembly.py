#!/usr/bin/env python3
"""Recall hit filtering and budgeted slice assembly helpers for NormaUdsAmbProvider."""

from __future__ import annotations

from typing import Any

try:
    from .norma_uds_text import (
        FUZZY_TRGM_THRESHOLD,
        AmbDocument,
        _CompactSliceIndex,
        _count_context_tokens,
        _pg_trgm_similarity,
    )
except ImportError:
    from norma_uds_text import (  # type: ignore[no-redef]
        FUZZY_TRGM_THRESHOLD,
        AmbDocument,
        _CompactSliceIndex,
        _count_context_tokens,
        _pg_trgm_similarity,
    )


def hit_atom_id(hit: dict[str, Any]) -> str | None:
    slot = hit.get("slot")
    if not isinstance(slot, str) or not slot:
        claim = hit.get("claim")
        if isinstance(claim, dict):
            slot = claim.get("slot")
    if isinstance(slot, str) and slot:
        tail = slot.rsplit(".", 1)[-1]
        if tail.startswith("amb_"):
            return tail
    aid = hit.get("atom_id")
    if isinstance(aid, str) and aid:
        return aid
    atom = hit.get("atom")
    if isinstance(atom, dict):
        inner = atom.get("atom_id")
        if isinstance(inner, str) and inner:
            return inner
    return None


def resolve_narrow_any(
    filters: dict[str, Any],
    vocab: set[str],
) -> tuple[list[set[str]] | None, set[str]]:
    specs = filters.get("narrow_any")
    if not specs:
        return None, set()
    name_vocab = [t for t in vocab if t.startswith("name:")]
    resolved_leaves: list[set[str]] = []
    extra_query_terms: set[str] = set()
    for spec in specs:
        raw_tags = spec.get("tags") or []
        if not raw_tags:
            continue
        mode = (spec.get("resolve") or "exact").lower()
        matched: set[str] = set()
        if mode == "fuzzy":
            for cand in raw_tags:
                if cand in vocab:
                    matched.add(cand)
                    continue
                if not cand.startswith("name:"):
                    continue
                cand_body = cand[5:]
                if len(cand_body) < 4:
                    continue
                for vtag in name_vocab:
                    vbody = vtag[5:]
                    if len(vbody) < 4:
                        continue
                    if _pg_trgm_similarity(cand_body, vbody) >= FUZZY_TRGM_THRESHOLD:
                        matched.add(vtag)
                        extra_query_terms.add(vbody)
        else:
            for cand in raw_tags:
                if cand in vocab:
                    matched.add(cand)
        resolved_leaves.append(matched)
    return resolved_leaves, extra_query_terms


def matches_tag_filters(
    doc_tags: set[str],
    filters: dict[str, Any],
    resolved_narrow_leaves: list[set[str]] | None,
) -> bool:
    for forbidden in filters.get("none") or []:
        if forbidden in doc_tags:
            return False
    for req_tag in filters.get("all") or []:
        if req_tag not in doc_tags:
            return False
    for grp in filters.get("any") or []:
        if grp and not any(t in doc_tags for t in grp):
            return False
    narrow = filters.get("narrow")
    if narrow and not any(t in doc_tags for t in narrow):
        return False
    if resolved_narrow_leaves is not None:
        if not any(bool(leaf & doc_tags) for leaf in resolved_narrow_leaves):
            return False
    return True


def assemble_filtered_docs(
    *,
    hits: list[dict[str, Any]],
    atom_to_slice: _CompactSliceIndex,
    docs: dict[str, dict[str, Any]],
    space_id: str,
    user_id: str | None,
    k: int,
    filters: dict[str, Any],
    resolved_narrow_leaves: list[set[str]] | None,
) -> list[AmbDocument]:
    out: list[AmbDocument] = []
    seen_docs: set[str] = set()
    for hit in hits:
        atom_id = hit_atom_id(hit)
        if not atom_id:
            continue
        loc = atom_to_slice.get(atom_id)
        if loc is None:
            continue
        doc_key, _chunk_idx = loc
        if doc_key in seen_docs:
            continue
        rec = docs.get(doc_key)
        if rec is None or rec["space_id"] != space_id:
            continue
        if user_id is not None and rec["user_id"] != user_id:
            continue
        if not matches_tag_filters(rec["tags"], filters, resolved_narrow_leaves):
            continue
        seen_docs.add(doc_key)
        out.append(
            AmbDocument(
                id=rec["id"],
                content=rec["content"],
                user_id=rec["user_id"],
                source_ids=[rec["id"]],
            )
        )
        if len(out) >= k:
            break
    return out


def expand_contiguous_window(
    *,
    full_text: str,
    doc_key: str,
    chunks: list[tuple[int, int]],
    center_idx: int,
    covered: set[tuple[str, int]],
    token_budget: int,
) -> list[int]:
    s0, e0 = chunks[center_idx]
    center_text = full_text[s0:e0]
    used_tokens = _count_context_tokens(center_text)
    if used_tokens > token_budget:
        return [center_idx]
    selected = [center_idx]
    left = center_idx - 1
    right = center_idx + 1
    max_radius = 6
    steps = 0
    while steps < max_radius and used_tokens < token_budget:
        progressed = False
        if right < len(chunks) and (doc_key, right) not in covered:
            sr, er = chunks[right]
            t_r = _count_context_tokens(full_text[sr:er]) + 2
            if used_tokens + t_r <= token_budget:
                selected.append(right)
                used_tokens += t_r
                right += 1
                progressed = True
        if left >= 0 and (doc_key, left) not in covered:
            sl, el = chunks[left]
            t_l = _count_context_tokens(full_text[sl:el]) + 2
            if used_tokens + t_l <= token_budget:
                selected.append(left)
                used_tokens += t_l
                left -= 1
                progressed = True
        if not progressed:
            break
        steps += 1
    selected.sort()
    return selected


def assemble_budgeted_slices(
    *,
    hits: list[dict[str, Any]],
    atom_to_slice: _CompactSliceIndex,
    docs: dict[str, dict[str, Any]],
    doc_chunks: dict[str, list[tuple[int, int]]],
    space_id: str,
    user_id: str | None,
    k: int,
    max_tokens: int,
) -> list[AmbDocument]:
    if max_tokens <= 0:
        return []
    target_slots = min(k, 8) if k > 16 else k
    remaining_tokens = max_tokens
    covered: set[tuple[str, int]] = set()
    out: list[AmbDocument] = []
    for hit in hits:
        if len(out) >= k or remaining_tokens <= 16:
            break
        atom_id = hit_atom_id(hit)
        if not atom_id:
            continue
        loc = atom_to_slice.get(atom_id)
        if loc is None:
            continue
        doc_key, center_idx = loc
        if (doc_key, center_idx) in covered:
            continue
        rec = docs.get(doc_key)
        if rec is None or rec["space_id"] != space_id:
            continue
        if user_id is not None and rec["user_id"] != user_id:
            continue
        chunks = doc_chunks.get(doc_key) or []
        if not chunks or center_idx >= len(chunks):
            continue
        full_text: str = rec["content"]
        slots_left = max(1, target_slots - len(out))
        slot_budget = min(remaining_tokens, max(160, remaining_tokens // slots_left))
        chosen_indices = expand_contiguous_window(
            full_text=full_text,
            doc_key=doc_key,
            chunks=chunks,
            center_idx=center_idx,
            covered=covered,
            token_budget=slot_budget,
        )
        if not chosen_indices:
            continue
        passage = "\n\n".join(
            full_text[chunks[idx][0] : chunks[idx][1]] for idx in chosen_indices
        )
        passage_tokens = _count_context_tokens(passage)
        if passage_tokens > remaining_tokens:
            s0, e0 = chunks[center_idx]
            single = full_text[s0:e0]
            single_tok = _count_context_tokens(single)
            if single_tok > remaining_tokens:
                continue
            chosen_indices = [center_idx]
            passage = single
            passage_tokens = single_tok
        for idx in chosen_indices:
            covered.add((doc_key, idx))
        remaining_tokens -= passage_tokens
        out.append(
            AmbDocument(
                id=rec["id"],
                content=passage,
                user_id=rec["user_id"],
                source_ids=[rec["id"]],
            )
        )
        if len(out) >= target_slots and remaining_tokens < 160:
            break
    return out


def assemble_plain_slices(
    *,
    hits: list[dict[str, Any]],
    atom_to_slice: _CompactSliceIndex,
    docs: dict[str, dict[str, Any]],
    doc_chunks: dict[str, list[tuple[int, int]]],
    space_id: str,
    user_id: str | None,
    k: int,
) -> list[AmbDocument]:
    out: list[AmbDocument] = []
    seen_slices: set[tuple[str, int]] = set()
    for hit in hits:
        atom_id = hit_atom_id(hit)
        if not atom_id:
            continue
        loc = atom_to_slice.get(atom_id)
        if loc is None or loc in seen_slices:
            continue
        doc_key, chunk_idx = loc
        rec = docs.get(doc_key)
        if rec is None or rec["space_id"] != space_id:
            continue
        if user_id is not None and rec["user_id"] != user_id:
            continue
        chunks = doc_chunks.get(doc_key) or []
        if chunk_idx >= len(chunks):
            continue
        s0, e0 = chunks[chunk_idx]
        seen_slices.add(loc)
        out.append(
            AmbDocument(
                id=rec["id"],
                content=rec["content"][s0:e0],
                user_id=rec["user_id"],
                source_ids=[rec["id"]],
            )
        )
        if len(out) >= k:
            break
    return out
