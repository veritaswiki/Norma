#!/usr/bin/env python3
"""Text slicing, tagging, compact indexing, and NRM2 UDS transport helpers for Norma AMB."""

from __future__ import annotations

from array import array
import asyncio
from dataclasses import dataclass, field
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import socket
import struct
from typing import Any

try:
    from memory_bench.memory.base import MemoryProvider as _BaseMemoryProvider
    from memory_bench.models import Document as AmbDocument
except ImportError:

    @dataclass
    class AmbDocument:  # type: ignore[no-redef]
        id: str
        content: str
        timestamp: str | None = None
        user_id: str | None = None
        tags: list[str] = field(default_factory=list)
        source_ids: list[str] = field(default_factory=list)

    class _BaseMemoryProvider:  # type: ignore[no-redef]
        name: str = "norma"
        description: str = ""
        kind: str = "local"
        concurrency: int = 4
        supports_filters: bool = True

        def initialize(self) -> None:
            pass

        def cleanup(self) -> None:
            pass

        def prepare(
            self,
            store_dir: Path,
            unit_ids: set[str] | None = None,
            reset: bool = True,
        ) -> None:
            pass

        async def async_ingest(self, documents: list[AmbDocument]) -> None:
            await asyncio.to_thread(self.ingest, documents)  # type: ignore[attr-defined]

        async def async_retrieve(
            self,
            query: str,
            k: int = 10,
            user_id: str | None = None,
            query_timestamp: str | None = None,
            filters: dict[str, Any] | None = None,
        ) -> tuple[list[AmbDocument], dict[str, Any] | None]:
            if filters is not None and self.supports_filters:
                return await asyncio.to_thread(
                    self.retrieve, query, k, user_id, query_timestamp, filters  # type: ignore[attr-defined]
                )
            return await asyncio.to_thread(
                self.retrieve, query, k, user_id, query_timestamp  # type: ignore[attr-defined]
            )


try:
    import tiktoken as _tiktoken

    _TIKTOKEN_ENC = _tiktoken.get_encoding("cl100k_base")
except Exception:
    _TIKTOKEN_ENC = None


NRM2_MAGIC = b"NRM2"
NRM2_VERSION = 1
NRM2_HEADER_STRUCT = struct.Struct("<4sHHHHIQ")
UDS_OPCODE_PING = 1
UDS_OPCODE_RECALL = 6
UDS_OPCODE_ASSERT_BATCH = 8
UDS_OPCODE_SHUTDOWN = 11

DEFAULT_DURABILITY = "bulk-ingest"
DEFAULT_MAX_ATOM_TOKENS = 195
DEFAULT_UDS_BATCH_MAX_ITEMS = 8192
DEFAULT_UDS_BATCH_MAX_BYTES = 12 * 1024 * 1024
DEFAULT_MAX_SHARDS = 1
DEFAULT_AUTO_CLI_SLICE_LIMIT = 5000
FUZZY_TRGM_THRESHOLD = 0.45

_WORD_RE = re.compile(r"[a-z0-9]+")
_SPACE_SAFE_RE = re.compile(r"[^a-zA-Z0-9_-]+")
_ASCII_PUNCT_BYTES = frozenset(b"!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~")

_HISTORICAL_RE = re.compile(
    r"\bhistorical record\b"
    r"|\bpreviously used\b"
    r"|\bpreviously wrote\b"
    r"|\blater replaced by\b"
    r"|\bstack replaced by\b"
    r"|\breplaced by\b"
    r"|\bwas evaluating\b"
    r"|\bwas debating\b"
    r"|\bresolved in favou?r of\b"
    r"|\bsuperseded\b",
    re.IGNORECASE,
)

_OPEN_QUESTION_RE = re.compile(
    r"\bnot decided\b"
    r"|\bundecided\b"
    r"|\bunresolved\b"
    r"|\bopen question\b"
    r"|\b(?:evaluating|debating)\b[^.]{0,100}\bvs\b",
    re.IGNORECASE,
)

_HEADER_STOP_WORDS = frozenset(
    {
        "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "in", "is",
        "it", "of", "on", "or", "over", "the", "to", "with", "old", "new", "mode",
        "level", "depth", "style", "type", "pref", "raw", "strategy", "decision",
        "service", "language", "framework", "database", "character", "cache",
        "entity", "explicit", "current",
    }
)

_SENTENCE_LEAD_VERBS = frozenset(
    {
        "reads", "wants", "prefers", "edits", "writes", "uses", "decided",
        "previously", "deploys", "frontend", "evaluating", "close", "protagonist",
        "debating", "other", "switched", "failed", "deep", "was", "is", "are",
        "has", "have", "had", "will", "should", "must", "can", "may", "runs",
        "managed", "depends", "documentation", "monorepo", "auth", "chapter",
        "go-style", "ci/cd",
    }
)


def _count_context_tokens(text: str) -> int:
    if not text:
        return 0
    if _TIKTOKEN_ENC is not None:
        return len(_TIKTOKEN_ENC.encode(text, disallowed_special=()))
    return max(1, (len(text) + 3) // 4)


def _norma_estimate_tokens(text: str) -> int:
    """Exact mirror of crates/norma-core/src/budget.rs::TokenCounter."""
    if not text:
        return 0
    raw = text.encode("utf-8")
    eff = len(raw)
    punct_runs = 0
    in_punct = False
    for b in raw:
        if b >= 0xE0:
            eff += 2
            in_punct = False
        elif b in _ASCII_PUNCT_BYTES:
            if not in_punct:
                punct_runs += 1
                in_punct = True
            else:
                eff += 1
        else:
            in_punct = False
    return (eff + 2) // 3 + (punct_runs // 2) + 2


def _norma_estimate_clause_value_tokens(text: str) -> int:
    if not text:
        return 0
    escaped = json.dumps(text, ensure_ascii=False)
    return _norma_estimate_tokens(escaped)


def _fast_norma_token_upper_bound(text: str) -> int:
    if not text:
        return 0
    escaped = json.dumps(text, ensure_ascii=False)
    raw_len = len(escaped.encode("utf-8"))
    return (raw_len * 3) // 4 + 4


def _fits_norma_atom(segment: str, max_atom_tokens: int) -> bool:
    if _fast_norma_token_upper_bound(segment) <= max_atom_tokens:
        return True
    return _norma_estimate_clause_value_tokens(segment) <= max_atom_tokens


def _space_id_for_user(user_id: str | None) -> str:
    if not user_id:
        return "amb_default"
    cleaned = _SPACE_SAFE_RE.sub("_", user_id.strip()).strip("_")[:40]
    digest = hashlib.blake2b(user_id.encode("utf-8"), digest_size=6).hexdigest()
    return f"amb_u_{cleaned}_{digest}" if cleaned else f"amb_u_{digest}"


def _parse_query_timestamp(
    query_timestamp: str | int | float | None,
) -> tuple[str | None, int | None]:
    if query_timestamp is None:
        return None, None
    if isinstance(query_timestamp, (int, float)):
        val = int(query_timestamp)
        ms = val * 1000 if abs(val) < 100_000_000_000 else val
        dt = datetime.fromtimestamp(ms / 1000.0, tz=timezone.utc)
        return dt.strftime("%Y-%m-%d"), ms

    raw = str(query_timestamp).strip()
    if not raw:
        return None, None
    if re.fullmatch(r"-?\d+", raw):
        val = int(raw)
        ms = val * 1000 if abs(val) < 100_000_000_000 else val
        dt = datetime.fromtimestamp(ms / 1000.0, tz=timezone.utc)
        return dt.strftime("%Y-%m-%d"), ms
    iso_date_only = re.fullmatch(r"(\d{4}-\d{2}-\d{2})", raw)
    if iso_date_only:
        date_str = iso_date_only.group(1)
        try:
            dt = datetime.strptime(date_str, "%Y-%m-%d").replace(tzinfo=timezone.utc)
            return date_str, int(dt.timestamp() * 1000)
        except ValueError:
            return date_str, None
    norm = raw[:-1] + "+00:00" if raw.endswith(("Z", "z")) else raw
    try:
        dt = datetime.fromisoformat(norm)
        dt = dt.replace(tzinfo=timezone.utc) if dt.tzinfo is None else dt.astimezone(timezone.utc)
        return dt.strftime("%Y-%m-%d"), int(dt.timestamp() * 1000)
    except ValueError:
        m = re.search(r"(\d{4}-\d{2}-\d{2})", raw)
        return (m.group(1), None) if m else (None, None)


def _pg_trigrams(text: str) -> set[str]:
    words = _WORD_RE.findall(text.lower())
    grams: set[str] = set()
    for w in words:
        padded = f"  {w} "
        for i in range(len(padded) - 2):
            grams.add(padded[i : i + 3])
    return grams


def _pg_trgm_similarity(a: str, b: str) -> float:
    ta = _pg_trigrams(a)
    tb = _pg_trigrams(b)
    if not ta or not tb:
        return 0.0
    return len(ta & tb) / len(ta | tb)


def _normalize_name(text: str) -> str:
    return " ".join(_WORD_RE.findall(text.lower()))


def _classify_state_tag(content: str) -> str:
    if _HISTORICAL_RE.search(content):
        return "state:historical"
    if _OPEN_QUESTION_RE.search(content):
        return "state:open_question"
    return "state:current"


def _extract_name_tags(content: str) -> set[str]:
    text = (content or "").strip()
    if not text or len(text) > 4096:
        return set()
    tokens = text.split()
    if not tokens:
        return set()
    first_tok = tokens[0]
    if not re.fullmatch(r"[a-z][a-z0-9_.-]{1,64}", first_tok):
        return set()

    tags: set[str] = set()

    def _add_phrase(phrase: str) -> None:
        norm = _normalize_name(phrase)
        if not norm:
            return
        words = norm.split()
        if len(words) == 1 and words[0] in _HEADER_STOP_WORDS:
            return
        tags.add(f"name:{norm}")

    canon_words = [w for w in first_tok.replace("_", " ").split() if w]
    _add_phrase(" ".join(canon_words))
    core_words = [w for w in canon_words if w not in _HEADER_STOP_WORDS]
    if core_words and core_words != canon_words:
        _add_phrase(" ".join(core_words))

    header_end = 1
    seen_lower_alias = False
    for idx in range(1, min(len(tokens), 24)):
        tok = tokens[idx]
        low = tok.lower().rstrip(".,;:!?")
        next_tok = tokens[idx + 1] if idx + 1 < len(tokens) else ""
        next_low = next_tok.lower().rstrip(".,;:!?")
        if tok.endswith(".") and not re.match(r"^[a-zA-Z]+\.[a-zA-Z]+$", tok):
            break
        is_all_caps = len(tok) >= 2 and tok.isupper() and tok.isalpha()
        if tok[0].isupper() and not is_all_caps:
            if low in _SENTENCE_LEAD_VERBS and idx >= 1:
                if low != "ci/cd" or next_low in ("runs", "uses", "is", "pipeline"):
                    break
            prev_low = tokens[idx - 1].lower().rstrip(".,;:!?")
            if low == prev_low and idx >= 2:
                break
            if idx >= 2 and next_tok and next_tok[0].islower() and next_low in {
                "is", "are", "was", "were", "uses", "runs", "of", "for", "with",
                "in", "on", "to", "by", "that", "who", "which", "managed",
                "depends", "route", "service", "prose", "expertise", "messages",
                "user", "third-person",
            }:
                break
            if seen_lower_alias and idx >= 3 and next_tok and next_tok[0].islower():
                if next_low not in ("type", "driver", "mode", "cli", "api", "7"):
                    break
        elif not tok[0].isupper():
            seen_lower_alias = True
        header_end = idx + 1

    header_tokens = tokens[1:header_end]
    is_relation_header = "depends" in canon_words
    for i, tok in enumerate(header_tokens):
        nxt = header_tokens[i + 1] if i + 1 < len(header_tokens) else ""
        if nxt.isdigit():
            _add_phrase(f"{tok} {nxt}")
            continue
        if tok.isdigit():
            continue
        if is_relation_header and len(_WORD_RE.findall(tok.lower())) == 1:
            continue
        _add_phrase(tok)
    if header_tokens:
        norm_header_words: list[str] = []
        for tok in header_tokens:
            norm_header_words.extend(_WORD_RE.findall(tok.lower()))
        for n in (2, 3):
            for i in range(len(norm_header_words) - n + 1):
                _add_phrase(" ".join(norm_header_words[i : i + n]))
    return tags


def slice_document_exact(
    text: str,
    max_atom_tokens: int = DEFAULT_MAX_ATOM_TOKENS,
) -> list[tuple[int, int]]:
    """Slice text into exact verbatim (start, end) spans with unplaced_chars == 0."""
    if not text or not text.strip():
        return []
    spans: list[tuple[int, int]] = []
    n = len(text)
    pos = 0
    while pos < n:
        sep = text.find("\n\n", pos)
        para_end = n if sep < 0 else sep
        s = pos
        e = para_end
        while s < e and text[s].isspace():
            s += 1
        while e > s and text[e - 1].isspace():
            e -= 1
        if s < e:
            _append_bounded_spans(text, s, e, max_atom_tokens, spans)
        if sep < 0:
            break
        pos = sep + 2
    return spans


def _append_bounded_spans(
    text: str,
    start: int,
    end: int,
    max_atom_tokens: int,
    out: list[tuple[int, int]],
) -> None:
    if _fits_norma_atom(text[start:end], max_atom_tokens):
        out.append((start, end))
        return
    cur = start
    approx_chars = max(64, int(max_atom_tokens * 2.6))
    while cur < end:
        while cur < end and text[cur].isspace():
            cur += 1
        if cur >= end:
            break
        hi = min(end, cur + approx_chars)
        if hi < end:
            while hi < end and _fits_norma_atom(text[cur:hi], max_atom_tokens):
                next_hi = min(end, hi + 96)
                if next_hi == hi or not _fits_norma_atom(text[cur:next_hi], max_atom_tokens):
                    break
                hi = next_hi
        if not _fits_norma_atom(text[cur:hi], max_atom_tokens):
            lo = cur + 1
            best = lo
            r = hi
            while lo <= r:
                mid = (lo + r) // 2
                if _fits_norma_atom(text[cur:mid], max_atom_tokens):
                    best = mid
                    lo = mid + 1
                else:
                    r = mid - 1
            hi = best
        if hi < end:
            floor = cur + max(1, (hi - cur) // 2)
            cut = -1
            for delim in ("\n", ". ", "? ", "! ", " "):
                found = text.rfind(delim, floor, hi)
                if found >= floor:
                    cut = found + (1 if delim in (". ", "? ", "! ") else 0)
                    break
            if cut > cur:
                hi = cut
        seg_end = hi
        while seg_end > cur and text[seg_end - 1].isspace():
            seg_end -= 1
        if seg_end <= cur:
            seg_end = min(end, cur + 1)
            hi = seg_end
        out.append((cur, seg_end))
        cur = hi


def _resolve_norma_bin(explicit: str | Path | None = None) -> Path:
    candidates: list[Path] = []
    if explicit is not None:
        candidates.append(Path(explicit))
    env_bin = os.environ.get("NORMA_BIN")
    if env_bin:
        candidates.append(Path(env_bin))
    repo_root = Path(__file__).resolve().parents[2]
    candidates.append(repo_root / "target" / "release" / "norma")
    candidates.append(repo_root / "target" / "debug" / "norma")
    which_bin = shutil.which("norma")
    if which_bin:
        candidates.append(Path(which_bin))
    for cand in candidates:
        if cand.is_file() and os.access(cand, os.X_OK):
            return cand
    searched = ", ".join(str(c) for c in candidates)
    raise FileNotFoundError(
        f"Norma binary not found (searched: {searched}). "
        "Build with `cargo build --release --locked -p norma-cli` or set NORMA_BIN."
    )


def _recv_exact(conn: socket.socket, n: int) -> bytes:
    chunks: list[bytes] = []
    remaining = n
    while remaining > 0:
        part = conn.recv(remaining)
        if not part:
            raise RuntimeError("Unexpected EOF reading NRM2 UDS response")
        chunks.append(part)
        remaining -= len(part)
    return b"".join(chunks)


def _uds_call(
    sock_path: Path,
    opcode: int,
    payload: dict[str, Any],
    request_id: int,
    timeout: float = 180.0,
) -> tuple[int, dict[str, Any]]:
    body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    header = NRM2_HEADER_STRUCT.pack(
        NRM2_MAGIC, NRM2_VERSION, 0, opcode, 0, len(body), request_id
    )
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.settimeout(timeout)
        conn.connect(str(sock_path))
        conn.sendall(header + body)
        raw_hdr = _recv_exact(conn, NRM2_HEADER_STRUCT.size)
        magic, _ver, _flags, _op, status, plen, _rid = NRM2_HEADER_STRUCT.unpack(raw_hdr)
        if magic != NRM2_MAGIC:
            raise RuntimeError(f"Invalid NRM2 response magic: {magic!r}")
        raw_body = _recv_exact(conn, plen) if plen else b"{}"
        return status, json.loads(raw_body.decode("utf-8"))


class _CompactSliceIndex:
    """Memory-compact mapping from sequential `amb_{seq:08x}` IDs to `(doc_key, chunk_idx)`."""

    __slots__ = ("_doc_keys", "_doc_key_to_id", "_doc_ids", "_chunk_ids")

    def __init__(self) -> None:
        self._doc_keys: list[str] = []
        self._doc_key_to_id: dict[str, int] = {}
        self._doc_ids = array("I")
        self._chunk_ids = array("I")

    def append(self, doc_key: str, chunk_idx: int) -> str:
        did = self._doc_key_to_id.get(doc_key)
        if did is None:
            did = len(self._doc_keys)
            self._doc_keys.append(doc_key)
            self._doc_key_to_id[doc_key] = did
        seq = len(self._doc_ids)
        self._doc_ids.append(did)
        self._chunk_ids.append(chunk_idx)
        return f"amb_{seq:08x}"

    def get(self, atom_id: str) -> tuple[str, int] | None:
        if not atom_id.startswith("amb_"):
            return None
        try:
            seq = int(atom_id[4:], 16)
        except ValueError:
            return None
        if seq < 0 or seq >= len(self._doc_ids):
            return None
        return self._doc_keys[self._doc_ids[seq]], self._chunk_ids[seq]

    def __len__(self) -> int:
        return len(self._doc_ids)

    def clear(self) -> None:
        self._doc_keys.clear()
        self._doc_key_to_id.clear()
        del self._doc_ids[:]
        del self._chunk_ids[:]
