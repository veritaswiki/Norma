#!/usr/bin/env python3
"""Standalone fair AMB (Agent Memory Benchmark) adapter for Norma v2.

Fairness & reliability invariants:
- Strict default NORMA_AMB_RETURN_RAW=0: SearchResult.raw_response is always None
  unless explicitly opted in, with zero implicit fallback.
- Timeline preservation under strict raw_response=None and <= 4,400 token budget:
  each returned Document.content carries a lightweight `[YYYY-MM-DD]` prefix on
  its first line whenever a document timestamp is available.
- Deadlock prevention: Norma MCP child stderr is redirected to `serve.stderr.log`
  on disk (never an undrained subprocess.PIPE) and automatically removed on close.
- Per-question JSONL receipt contract with dataset snapshot hash, question order,
  model/prompt version, G0-G3 gate config, raw_response_is_none assertion,
  itemized tokens, latency p50/p95, and error/retry statistics.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import re
import shutil
import tempfile
import threading
import time
from typing import Any, Callable, Sequence

try:
    from .norma_mcp_proc import NormaMcpProcess, NormaProcessError
    from .norma_receipts import (
        RECEIPT_SCHEMA_VERSION,
        QuestionReceipt,
        ReceiptWriter,
        TokenUsage,
        compute_dataset_hash,
        compute_percentile,
        summarize_jsonl,
        summarize_receipt_records,
    )
except ImportError:
    from norma_mcp_proc import (  # type: ignore[no-redef]
        NormaMcpProcess,
        NormaProcessError,
    )
    from norma_receipts import (  # type: ignore[no-redef]
        RECEIPT_SCHEMA_VERSION,
        QuestionReceipt,
        ReceiptWriter,
        TokenUsage,
        compute_dataset_hash,
        compute_percentile,
        summarize_jsonl,
        summarize_receipt_records,
    )

DEFAULT_MAX_TOKENS = 4400
MAX_ALLOWED_TOKENS = 16384

_ISO_DATE_RE = re.compile(r"(?<!\d)(\d{4})[-/](\d{2})[-/](\d{2})(?!\d)")
_LEADING_BRACKET_DATE_RE = re.compile(r"^\[(\d{4}-\d{2}-\d{2})(?:\s*\||\])")
_FRAME_TAG_LINE_RE = re.compile(
    r"^\[(?:/?[A-Z][A-Z0-9_]*(?:\s+[a-z0-9_]+=\S+)*|!INCOMPLETE)\]$"
)
_NORM2_FACT_LINE_RE = re.compile(
    r"^\[([cb]3:[0-9a-f]+)\s+E[0-3]\]\s+(\S+)\s+=\s+\"(.*)\"$"
)
_NORM2_BLOB_LINE_RE = re.compile(
    r'^\[([cb]3:[0-9a-f]+)\s+E[0-3]\s+BLOB\]\s+(\S+)\s+=>\s+@blob:(b3:[0-9a-f]+)\s+"(.*)"$'
)
_DOC_SLOT_RE = re.compile(r"^session:([^:]+):([^.]+)\.doc_(.+)$")
_DEREF_BATCH_SIZE = 16
_DEREF_MAX_BYTE_LIMIT = 16384
_MIN_HYDRATE_BLOB_CAP = 65536


def _is_transport_error(proc: NormaMcpProcess, exc: NormaProcessError) -> bool:
    if not proc.is_alive():
        return True
    msg = str(exc).lower()
    return any(
        tok in msg
        for tok in (
            "mcp timeout",
            "mcp eof",
            "mcp write failed",
            "mcp batch write failed",
            "mcp invalid json line",
        )
    )


def _normalize_durability(raw: str) -> str:
    val = raw.strip().lower()
    if val == "bulk-ingest":
        return "bulk"
    if val in ("normal", "full", "bulk"):
        return val
    raise ValueError(
        f"durability must be normal|full|bulk, got {raw!r}"
    )


def _parse_bool_env(name: str, default: bool = False) -> bool:
    raw = os.environ.get(name)
    if raw is None:
        return default
    val = raw.strip().lower()
    if val in ("1", "true", "yes", "on"):
        return True
    if val in ("0", "false", "no", "off", ""):
        return False
    raise ValueError(f"invalid boolean environment variable {name}={raw!r}")


def extract_iso_date(timestamp: str | int | float | None) -> str | None:
    """Normalize an ISO date/datetime string or Unix timestamp (s/ms) to YYYY-MM-DD."""
    if timestamp is None:
        return None
    if isinstance(timestamp, (int, float)) and not isinstance(timestamp, bool):
        if not math.isfinite(timestamp):
            return None
        secs = float(timestamp)
        if abs(secs) >= 1e11:
            secs /= 1000.0
        try:
            dt = datetime.fromtimestamp(secs, tz=timezone.utc)
        except (OverflowError, OSError, ValueError):
            return None
        if 1900 <= dt.year <= 2100:
            return dt.strftime("%Y-%m-%d")
        return None

    text = str(timestamp).strip()
    if not text:
        return None
    if re.fullmatch(r"-?\d+", text):
        return extract_iso_date(int(text))
    match = _ISO_DATE_RE.search(text)
    if not match:
        return None
    year, month, day = int(match.group(1)), int(match.group(2)), int(match.group(3))
    try:
        dt = datetime(year, month, day, tzinfo=timezone.utc)
    except ValueError:
        return None
    return dt.strftime("%Y-%m-%d")


def format_document_content(content: str, timestamp: str | int | float | None) -> str:
    """Present Document.timestamp as a lightweight `[YYYY-MM-DD]` prefix on line 1."""
    iso = extract_iso_date(timestamp)
    if not iso:
        return content
    stripped = content.lstrip()
    if _LEADING_BRACKET_DATE_RE.match(stripped):
        return content
    first_line = stripped.splitlines()[0] if stripped else ""
    if f"[{iso}]" in first_line or f"[{iso} |" in first_line:
        return content
    if not content:
        return f"[{iso}]"
    return f"[{iso}] {content}"


def estimate_tokens(text: str) -> int:
    """Deterministic lightweight token estimate (~4 chars/token)."""
    if not text:
        return 0
    return max(1, (len(text) + 3) // 4)


@dataclass
class Document:
    """Standard AMB-compatible retrieved or ingested memory document."""

    doc_id: str
    content: str
    timestamp: str | None = None
    session_id: str | None = None
    role: str | None = None
    score: float = 0.0
    metadata: dict[str, Any] = field(default_factory=dict)


@dataclass
class SearchResult:
    """Standard AMB-compatible search result."""

    documents: list[Document]
    raw_response: str | None = None
    retrieval_tokens: int = 0
    latency_ms: float = 0.0
    metadata: dict[str, Any] = field(default_factory=dict)


@dataclass(frozen=True)
class NormaProviderConfig:
    """Configuration for NormaMemoryProvider with strict fairness defaults."""

    norma_bin: str = "norma"
    data_dir: Path | None = None
    space_id: str = "amb"
    max_tokens: int = DEFAULT_MAX_TOKENS
    return_raw: bool = False
    timeout_s: float = 30.0
    session: str = "default"
    durability: str = "normal"

    def __post_init__(self) -> None:
        if self.max_tokens < 64 or self.max_tokens > MAX_ALLOWED_TOKENS:
            raise ValueError(
                f"max_tokens must be in 64..={MAX_ALLOWED_TOKENS}, got {self.max_tokens}"
            )
        if self.timeout_s <= 0:
            raise ValueError(f"timeout_s must be > 0, got {self.timeout_s}")
        object.__setattr__(self, "durability", _normalize_durability(self.durability))

    @classmethod
    def from_env(
        cls,
        *,
        norma_bin: str | None = None,
        data_dir: Path | None = None,
        space_id: str | None = None,
        max_tokens: int | None = None,
        return_raw: bool | None = None,
        durability: str | None = None,
    ) -> NormaProviderConfig:
        env_return_raw = (
            return_raw
            if return_raw is not None
            else _parse_bool_env("NORMA_AMB_RETURN_RAW", default=False)
        )
        env_max_tokens = (
            max_tokens
            if max_tokens is not None
            else int(os.environ.get("NORMA_AMB_MAX_TOKENS", str(DEFAULT_MAX_TOKENS)))
        )
        env_durability = (
            durability
            if durability is not None
            else os.environ.get("NORMA_AMB_DURABILITY", "normal")
        )
        return cls(
            norma_bin=norma_bin or os.environ.get("NORMA_BIN", "norma"),
            data_dir=data_dir,
            space_id=space_id or os.environ.get("NORMA_AMB_SPACE", "amb"),
            max_tokens=env_max_tokens,
            return_raw=env_return_raw,
            durability=env_durability,
        )


def pack_documents_to_budget(
    docs: Sequence[Document],
    max_tokens: int = DEFAULT_MAX_TOKENS,
) -> tuple[list[Document], int]:
    """Format documents with `[YYYY-MM-DD]` first-line dates from doc.timestamp and cap total tokens."""
    packed: list[Document] = []
    used = 0
    for doc in docs:
        iso = extract_iso_date(doc.timestamp)
        formatted = format_document_content(doc.content, iso)
        cost = estimate_tokens(formatted)
        if used + cost > max_tokens:
            remaining_tokens = max_tokens - used
            if remaining_tokens <= 0:
                break
            max_chars = remaining_tokens * 4
            if max_chars < 16:
                break
            formatted = formatted[:max_chars].rstrip()
            cost = estimate_tokens(formatted)
            if used + cost > max_tokens:
                break
        packed.append(
            Document(
                doc_id=doc.doc_id,
                content=formatted,
                timestamp=iso or doc.timestamp,
                session_id=doc.session_id,
                role=doc.role,
                score=doc.score,
                metadata=dict(doc.metadata),
            )
        )
        used += cost
        if used >= max_tokens:
            break
    return packed, used


def _extract_claim_text_and_blob_id(claim: dict[str, Any]) -> tuple[str, str | None]:
    """Extract readable text and optional blob_id from a full Norma v2 Claim dict."""
    payload = claim.get("payload")
    if not isinstance(payload, dict):
        return "", None
    if isinstance(payload.get("fact"), dict):
        return str(payload["fact"].get("value") or "").strip(), None
    if isinstance(payload.get("blob"), dict):
        blob = payload["blob"]
        bid = str(blob.get("blob_id") or "").strip()
        if not bid:
            blobs = claim.get("blobs")
            if isinstance(blobs, list) and blobs and isinstance(blobs[0], str):
                bid = blobs[0].strip()
        hint = str(blob.get("hint") or "").strip()
        return hint, (bid or None)
    if isinstance(payload.get("rule"), dict):
        rule = payload["rule"]
        rule_text = str(rule.get("rule") or "").strip()
        redirect = rule.get("redirect")
        if isinstance(redirect, str) and redirect.strip():
            redir = redirect.strip()
            if rule.get("forbid"):
                return (
                    f"{rule_text} => USE {redir}" if rule_text else f"USE {redir}",
                    None,
                )
            return (f"{rule_text} => {redir}" if rule_text else redir), None
        return rule_text, None
    if isinstance(payload.get("procedure"), dict):
        proc = payload["procedure"]
        parts: list[str] = []
        steps = proc.get("steps")
        if isinstance(steps, list):
            joined = "; ".join(str(s).strip() for s in steps if str(s).strip())
            if joined:
                parts.append(f"do: {joined}")
        expect = str(proc.get("expect") or "").strip()
        if expect:
            parts.append(f"expect: {expect}")
        return " | ".join(parts), None
    if isinstance(payload.get("retract"), dict):
        reason = str(payload["retract"].get("reason") or "").strip()
        return (f"RETRACT: {reason}" if reason else "RETRACT"), None
    return "", None


def _claim_may_be_shrunk_in_place(claim: dict[str, Any]) -> bool:
    """Return True if encode_deref_mcp may have shrunk this single claim in-place."""
    compact_len = len(
        json.dumps(claim, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    )
    if compact_len >= 14_000:
        return True
    evidence = claim.get("evidence")
    if isinstance(evidence, str) and evidence.endswith("...[truncated]"):
        return True
    payload = claim.get("payload")
    if not isinstance(payload, dict):
        return True
    if isinstance(payload.get("fact"), dict):
        val = payload["fact"].get("value")
        return not isinstance(val, str) or not val or val.endswith("...[truncated]")
    if isinstance(payload.get("rule"), dict):
        rule = payload["rule"].get("rule")
        redir = payload["rule"].get("redirect")
        if not isinstance(rule, str) or not rule or rule.endswith("...[truncated]"):
            return True
        if isinstance(redir, str) and (not redir or redir.endswith("...[truncated]")):
            return True
        return False
    if isinstance(payload.get("procedure"), dict):
        proc = payload["procedure"]
        expect = proc.get("expect")
        steps = proc.get("steps")
        if not isinstance(expect, str) or not expect or expect.endswith("...[truncated]"):
            return True
        if not isinstance(steps, list) or not steps:
            return True
        return any(
            isinstance(s, str) and s.endswith("...[truncated]") for s in steps
        )
    if isinstance(payload.get("blob"), dict):
        hint = payload["blob"].get("hint")
        return not isinstance(hint, str) or not hint or hint.endswith("...[truncated]")
    if isinstance(payload.get("retract"), dict):
        reason = payload["retract"].get("reason")
        return not isinstance(reason, str) or not reason or reason.endswith("...[truncated]")
    return True


def _hits_need_deref(payload: dict[str, Any]) -> bool:
    """Return True when mem_project returned compact hits lacking inline content."""
    if payload.get("documents") or payload.get("items"):
        return False
    hits = payload.get("hits")
    if not isinstance(hits, list) or not hits:
        return False
    saw_compact = False
    for h in hits:
        if not isinstance(h, dict):
            continue
        if any(h.get(k) for k in ("content", "text", "value", "claim")):
            return False
        if isinstance(h.get("id"), str) and h["id"].strip():
            saw_compact = True
    return saw_compact


def _extract_item_content_and_meta(
    item: dict[str, Any], idx: int
) -> tuple[str, str, str | None, str | None, str | None, float, dict[str, Any]]:
    claim = item.get("claim") if isinstance(item.get("claim"), dict) else None
    content = str(
        item.get("content") or item.get("text") or item.get("value") or ""
    ).strip()
    slot = str(item.get("slot") or (claim.get("slot") if claim else "") or "")
    if not content and claim is not None:
        content, _ = _extract_claim_text_and_blob_id(claim)
    doc_id = str(
        item.get("doc_id")
        or item.get("atom_id")
        or (claim.get("id") if claim else "")
        or item.get("id")
        or f"doc-{idx}"
    )
    session_id = item.get("session_id")
    role = item.get("role")
    m_slot = _DOC_SLOT_RE.match(slot)
    if m_slot:
        session_id = session_id or m_slot.group(1)
        role = role or m_slot.group(2)
        if not item.get("doc_id"):
            doc_id = m_slot.group(3)
    ts = item.get("timestamp") or item.get("date") or item.get("event_date")
    iso = extract_iso_date(ts)
    if iso is None and content:
        m_lead = _LEADING_BRACKET_DATE_RE.match(content)
        if m_lead:
            iso = m_lead.group(1)
    if "score" in item:
        raw_score = item["score"]
        scale = 1.0
    elif "score_milli" in item:
        raw_score = item["score_milli"]
        scale = 0.001
    else:
        raw_score = 0.0
        scale = 1.0
    try:
        score = float(raw_score) * scale
    except (TypeError, ValueError):
        score = 0.0
    meta = {
        k: v
        for k, v in item.items()
        if k
        not in (
            "doc_id",
            "content",
            "text",
            "value",
            "timestamp",
            "score",
            "claim",
        )
    }
    return doc_id, content, iso, session_id, role, score, meta


def _extract_documents_from_project_payload(payload: dict[str, Any]) -> list[Document]:
    """Parse structured documents from a Norma v2 mem_project payload."""
    docs: list[Document] = []

    raw_items = (
        payload.get("documents") or payload.get("items") or payload.get("hits")
    )
    hit_scores_by_slot: dict[str, float] = {}
    if isinstance(raw_items, list):
        for idx, item in enumerate(raw_items):
            if not isinstance(item, dict):
                continue
            slot = str(
                item.get("slot")
                or (
                    item["claim"].get("slot")
                    if isinstance(item.get("claim"), dict)
                    else ""
                )
                or ""
            )
            if slot and "score_milli" in item:
                try:
                    hit_scores_by_slot[slot] = float(item["score_milli"]) / 1000.0
                except (TypeError, ValueError):
                    pass
            doc_id, content, iso, session_id, role, score, meta = (
                _extract_item_content_and_meta(item, idx)
            )
            if not content:
                continue
            docs.append(
                Document(
                    doc_id=doc_id,
                    content=content,
                    timestamp=iso,
                    session_id=session_id,
                    role=role,
                    score=score,
                    metadata=meta,
                )
            )
        if docs:
            return docs

    full_text = str(payload.get("full_text") or payload.get("text") or "").strip()
    if not full_text:
        return docs

    norm2_by_slot: dict[str, Document] = {}
    ordered_lines: list[Document] = []
    for idx, line in enumerate(full_text.splitlines()):
        stripped = line.strip()
        if (
            not stripped
            or stripped.startswith("===")
            or stripped.startswith("---")
            or _FRAME_TAG_LINE_RE.match(stripped)
        ):
            continue
        m_fact = _NORM2_FACT_LINE_RE.match(stripped)
        m_blob = None if m_fact else _NORM2_BLOB_LINE_RE.match(stripped)
        if m_fact:
            short_id, slot, val = m_fact.group(1), m_fact.group(2), m_fact.group(3)
            m_slot = _DOC_SLOT_RE.match(slot)
            doc_id = m_slot.group(3) if m_slot else short_id
            session_id = m_slot.group(1) if m_slot else None
            role = m_slot.group(2) if m_slot else None
            m_lead = _LEADING_BRACKET_DATE_RE.match(val)
            iso = m_lead.group(1) if m_lead else None
            doc = Document(
                doc_id=doc_id,
                content=val,
                timestamp=iso,
                session_id=session_id,
                role=role,
                score=hit_scores_by_slot.get(slot, 0.0),
                metadata={"slot": slot, "claim_short_id": short_id},
            )
            norm2_by_slot[slot] = doc
            ordered_lines.append(doc)
        elif m_blob:
            short_id, slot, blob_id, hint = (
                m_blob.group(1),
                m_blob.group(2),
                m_blob.group(3),
                m_blob.group(4),
            )
            m_slot = _DOC_SLOT_RE.match(slot)
            doc_id = m_slot.group(3) if m_slot else short_id
            session_id = m_slot.group(1) if m_slot else None
            role = m_slot.group(2) if m_slot else None
            m_lead = _LEADING_BRACKET_DATE_RE.match(hint)
            iso = m_lead.group(1) if m_lead else None
            doc = Document(
                doc_id=doc_id,
                content=hint,
                timestamp=iso,
                session_id=session_id,
                role=role,
                score=hit_scores_by_slot.get(slot, 0.0),
                metadata={
                    "slot": slot,
                    "claim_short_id": short_id,
                    "blob_id": blob_id,
                },
            )
            norm2_by_slot[slot] = doc
            ordered_lines.append(doc)
        else:
            ordered_lines.append(
                Document(
                    doc_id=f"line-{idx}",
                    content=stripped,
                    timestamp=None,
                )
            )

    if hit_scores_by_slot and norm2_by_slot:
        ranked: list[Document] = []
        seen_slots: set[str] = set()
        for item in raw_items if isinstance(raw_items, list) else []:
            if not isinstance(item, dict):
                continue
            slot = str(item.get("slot") or "")
            if slot in norm2_by_slot and slot not in seen_slots:
                seen_slots.add(slot)
                ranked.append(norm2_by_slot[slot])
        if ranked:
            return ranked
    return ordered_lines


_extract_documents_from_compile_payload = _extract_documents_from_project_payload


class NormaMemoryProvider:
    """Fair AMB MemoryProvider backed by Norma v2 MCP over stdio."""

    def __init__(
        self,
        config: NormaProviderConfig | None = None,
        *,
        command_override: Sequence[str] | None = None,
        process_factory: Callable[[Sequence[str], Path, float], NormaMcpProcess] | None = None,
    ) -> None:
        self.config = config or NormaProviderConfig.from_env()
        self._owns_data_dir = self.config.data_dir is None
        self._data_dir = (
            Path(tempfile.mkdtemp(prefix="norma-amb-store-"))
            if self.config.data_dir is None
            else Path(self.config.data_dir)
        )
        self._data_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        try:
            self._data_dir.chmod(0o700)
        except OSError:
            pass
        self._command = (
            list(command_override)
            if command_override is not None
            else [
                self.config.norma_bin,
                "--data-dir",
                str(self._data_dir),
                "mcp",
                "--session",
                self.config.session,
                "--durability",
                self.config.durability,
            ]
        )
        self._process_factory = process_factory
        self._proc_lock = threading.Lock()
        self._proc: NormaMcpProcess | None = None
        self._initialized = False

    def _reset_proc(self, expected: NormaMcpProcess | None = None) -> None:
        with self._proc_lock:
            if expected is not None and self._proc is not expected:
                return
            proc = self._proc
            self._proc = None
            self._initialized = False
        if proc is not None:
            proc.close()

    def _ensure_started(self) -> NormaMcpProcess:
        to_close: list[NormaMcpProcess] = []
        try:
            with self._proc_lock:
                if self._proc is not None and not self._proc.is_alive():
                    to_close.append(self._proc)
                    self._proc = None
                    self._initialized = False
                if self._proc is None:
                    if self._process_factory is not None:
                        proc = self._process_factory(
                            self._command, self._data_dir, self.config.timeout_s
                        )
                    else:
                        proc = NormaMcpProcess(
                            self._command,
                            work_dir=self._data_dir,
                            timeout_s=self.config.timeout_s,
                        )
                    try:
                        proc.start()
                        proc.initialize()
                    except Exception:
                        to_close.append(proc)
                        raise
                    self._proc = proc
                    self._initialized = True
                elif not self._initialized:
                    try:
                        self._proc.initialize()
                    except Exception:
                        to_close.append(self._proc)
                        self._proc = None
                        self._initialized = False
                        raise
                    self._initialized = True
                return self._proc
        finally:
            for stale in to_close:
                stale.close()

    def add_documents(
        self,
        documents: Sequence[Document],
        *,
        space_id: str | None = None,
    ) -> int:
        if not documents:
            return 0
        proc = self._ensure_started()
        target_space = space_id or self.config.space_id
        calls: list[tuple[str, dict[str, Any]]] = []
        for idx, doc in enumerate(documents):
            formatted = format_document_content(doc.content, doc.timestamp)
            doc_tag = doc.doc_id or str(idx)
            slot = (
                f"session:{doc.session_id or 'default'}:"
                f"{doc.role or 'user'}.doc_{doc_tag}"
            )
            calls.append(
                (
                    "mem_claim",
                    {
                        "space": target_space,
                        "slot": slot,
                        "kind": "fact",
                        "value": formatted,
                        "trust": "verified", "source_role": "observation",
                        "evidence": f"amb:{doc_tag}",
                    },
                )
            )
        try:
            proc.call_tools_batch(calls)
        except NormaProcessError as exc:
            if _is_transport_error(proc, exc):
                self._reset_proc(expected=proc)
            raise
        return len(calls)

    def _hydrate_hits_via_deref(
        self,
        proc: NormaMcpProcess,
        *,
        target_space: str,
        payload: dict[str, Any],
        effective_budget: int,
    ) -> tuple[list[Document], bool]:
        hits = payload.get("hits")
        if not isinstance(hits, list):
            return [], False

        ordered_ids: list[str] = []
        seen_ids: set[str] = set()
        for h in hits:
            if not isinstance(h, dict):
                continue
            cid = h.get("id")
            if isinstance(cid, str):
                cid = cid.strip()
                if cid and cid not in seen_ids:
                    seen_ids.add(cid)
                    ordered_ids.append(cid)

        claims_by_id: dict[str, dict[str, Any]] = {}
        not_found_ids: set[str] = set()
        hydrated_truncated = False

        def _fetch_claim_batch(chunk: list[str]) -> None:
            nonlocal hydrated_truncated
            if not chunk:
                return
            resp = proc.call_tool(
                "mem_deref",
                {"space": target_space, "ids": chunk},
            )
            returned_ids: set[str] = set()
            for c in resp.get("claims") or []:
                if isinstance(c, dict) and isinstance(c.get("id"), str):
                    cid = c["id"]
                    claims_by_id[cid] = c
                    returned_ids.add(cid)
            for nf in resp.get("not_found") or []:
                if isinstance(nf, str):
                    not_found_ids.add(nf)
            refetched_id: str | None = None
            if resp.get("truncated") and len(chunk) > 1 and len(returned_ids) == 1:
                only_id = next(iter(returned_ids))
                only_claim = claims_by_id.get(only_id)
                if only_claim is not None and _claim_may_be_shrunk_in_place(only_claim):
                    returned_ids.discard(only_id)
                    claims_by_id.pop(only_id, None)
                    refetched_id = only_id
                    _fetch_claim_batch([only_id])
            missing = [
                cid
                for cid in chunk
                if cid not in returned_ids
                and cid not in not_found_ids
                and cid != refetched_id
            ]
            if missing and resp.get("truncated") and len(chunk) > 1:
                step = max(1, min(len(missing), len(chunk) // 2))
                for i in range(0, len(missing), step):
                    _fetch_claim_batch(missing[i : i + step])
            elif resp.get("truncated") and refetched_id is None:
                hydrated_truncated = True

        for i in range(0, len(ordered_ids), _DEREF_BATCH_SIZE):
            _fetch_claim_batch(ordered_ids[i : i + _DEREF_BATCH_SIZE])

        max_blob_bytes = max(effective_budget * 8, _MIN_HYDRATE_BLOB_CAP)
        blob_cache: dict[str, tuple[str, bool]] = {}

        def _fetch_blob_text(blob_id: str) -> tuple[str, bool]:
            if blob_id in blob_cache:
                return blob_cache[blob_id]
            parts: list[bytes] = []
            offset = 0
            truncated = False
            while offset < max_blob_bytes:
                remaining = max_blob_bytes - offset
                byte_limit = min(_DEREF_MAX_BYTE_LIMIT, remaining)
                resp = proc.call_tool(
                    "mem_deref",
                    {
                        "space": target_space,
                        "ids": [blob_id],
                        "byte_offset": offset,
                        "byte_limit": byte_limit,
                    },
                )
                blobs = resp.get("blobs") or []
                if not blobs or not isinstance(blobs[0], dict):
                    if resp.get("truncated"):
                        truncated = True
                    break
                page = blobs[0]
                text_utf8 = page.get("text_utf8")
                try:
                    page_len = int(page.get("byte_len") or 0)
                except (TypeError, ValueError):
                    page_len = 0
                page_trunc = bool(page.get("truncated"))
                if not isinstance(text_utf8, str):
                    truncated = True
                    break
                parts.append(text_utf8.encode("utf-8"))
                if page_trunc:
                    if page_len <= 0:
                        truncated = True
                        break
                    offset += page_len
                    if offset >= max_blob_bytes:
                        truncated = True
                        break
                    continue
                break
            full_text = b"".join(parts).decode("utf-8", errors="replace").strip()
            blob_cache[blob_id] = (full_text, truncated)
            return full_text, truncated

        fallback_by_slot: dict[str, Document] = {}
        fallback_by_short_id: dict[str, Document] = {}
        if len(claims_by_id) < len(ordered_ids):
            for fb_doc in _extract_documents_from_project_payload(payload):
                fb_slot = fb_doc.metadata.get("slot")
                if isinstance(fb_slot, str) and fb_slot:
                    fallback_by_slot.setdefault(fb_slot, fb_doc)
                fb_sid = fb_doc.metadata.get("claim_short_id")
                if isinstance(fb_sid, str) and fb_sid:
                    fallback_by_short_id.setdefault(fb_sid, fb_doc)

        docs: list[Document] = []
        for idx, hit in enumerate(hits):
            if not isinstance(hit, dict):
                continue
            hit_id = str(hit.get("id") or "").strip()
            claim = claims_by_id.get(hit_id)
            if claim is None:
                hit_slot = str(hit.get("slot") or "")
                fb = fallback_by_slot.get(hit_slot)
                if fb is None and hit_id:
                    fb = fallback_by_short_id.get(hit_id[:11])
                if fb is not None:
                    docs.append(fb)
                continue

            content, blob_id = _extract_claim_text_and_blob_id(claim)
            if blob_id:
                blob_text, blob_trunc = _fetch_blob_text(blob_id)
                if blob_trunc:
                    hydrated_truncated = True
                if blob_text:
                    content = blob_text
            if not content:
                continue

            enriched = dict(hit)
            enriched["claim"] = claim
            enriched["content"] = content
            doc_id, resolved_content, iso, session_id, role, score, meta = (
                _extract_item_content_and_meta(enriched, idx)
            )
            if blob_id:
                meta["blob_id"] = blob_id
            docs.append(
                Document(
                    doc_id=doc_id,
                    content=resolved_content,
                    timestamp=iso,
                    session_id=session_id,
                    role=role,
                    score=score,
                    metadata=meta,
                )
            )
        return docs, hydrated_truncated

    def search(
        self,
        query: str,
        *,
        question_date: str | None = None,
        reference_timestamp_ms: int | None = None,
        max_tokens: int | None = None,
        space_id: str | None = None,
    ) -> SearchResult:
        proc = self._ensure_started()
        t0 = time.monotonic()
        effective_budget = min(
            max_tokens if max_tokens is not None else self.config.max_tokens,
            MAX_ALLOWED_TOKENS,
        )
        target_space = space_id or self.config.space_id
        args: dict[str, Any] = {
            "space": target_space,
            "query": query,
            "max_tokens": effective_budget,
        }
        if reference_timestamp_ms is not None:
            args["as_of_ms"] = int(reference_timestamp_ms)

        hydrated_truncated = False
        try:
            payload = proc.call_tool("mem_project", args)
            if _hits_need_deref(payload):
                parsed_docs, hydrated_truncated = self._hydrate_hits_via_deref(
                    proc,
                    target_space=target_space,
                    payload=payload,
                    effective_budget=effective_budget,
                )
            else:
                parsed_docs = _extract_documents_from_project_payload(payload)
        except NormaProcessError as exc:
            if _is_transport_error(proc, exc):
                self._reset_proc(expected=proc)
            raise
        latency_ms = (time.monotonic() - t0) * 1000.0

        packed_docs, retrieval_tokens = pack_documents_to_budget(
            parsed_docs, max_tokens=effective_budget
        )

        # Strict fairness invariant: NORMA_AMB_RETURN_RAW=0 => raw_response is ALWAYS None.
        raw_response: str | None = None
        if self.config.return_raw:
            raw_text = payload.get("full_text")
            if isinstance(raw_text, str):
                raw_response = raw_text
            else:
                raw_response = json.dumps(payload, ensure_ascii=False)

        meta: dict[str, Any] = {
            "space_id": target_space,
            "budget_tokens": effective_budget,
            "return_raw": self.config.return_raw,
        }
        if payload.get("truncated") or hydrated_truncated:
            meta["truncated"] = True
        if question_date is not None and question_date.strip():
            meta["question_date"] = extract_iso_date(question_date) or question_date.strip()

        return SearchResult(
            documents=packed_docs,
            raw_response=raw_response,
            retrieval_tokens=retrieval_tokens,
            latency_ms=latency_ms,
            metadata=meta,
        )

    def close(self) -> None:
        self._reset_proc()
        if self._owns_data_dir:
            shutil.rmtree(self._data_dir, ignore_errors=True)

    def __enter__(self) -> NormaMemoryProvider:
        self._ensure_started()
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()


try:
    from .norma_uds_amb import (
        DEFAULT_DURABILITY,
        DEFAULT_MAX_SHARDS,
        DEFAULT_UDS_BATCH_MAX_BYTES,
        DEFAULT_UDS_BATCH_MAX_ITEMS,
        NormaBatchAmbProvider,
        NormaUdsAmbProvider,
        slice_document_exact,
    )
except ImportError:
    from norma_uds_amb import (  # type: ignore[no-redef]
        DEFAULT_DURABILITY,
        DEFAULT_MAX_SHARDS,
        DEFAULT_UDS_BATCH_MAX_BYTES,
        DEFAULT_UDS_BATCH_MAX_ITEMS,
        NormaBatchAmbProvider,
        NormaUdsAmbProvider,
        slice_document_exact,
    )
