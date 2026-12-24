#!/usr/bin/env python3
"""Standalone fair AMB (Agent Memory Benchmark) adapter for Norma.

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
MAX_ALLOWED_TOKENS = 8192

_ISO_DATE_RE = re.compile(r"(?<!\d)(\d{4})[-/](\d{2})[-/](\d{2})(?!\d)")
_LEADING_BRACKET_DATE_RE = re.compile(r"^\[(\d{4}-\d{2}-\d{2})(?:\s*\||\])")
_FRAME_TAG_LINE_RE = re.compile(r"^\[/?[A-Z][A-Z0-9_]*\]$")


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
    prefix_ratio: float = 0.0
    return_raw: bool = False
    timeout_s: float = 30.0
    harness: str = "amb-adapter"
    agent: str = "norma-amb"
    session: str = "default"
    max_compile_rounds: int = 1
    auto_deref_blobs: bool = False

    def __post_init__(self) -> None:
        if self.max_tokens < 64 or self.max_tokens > MAX_ALLOWED_TOKENS:
            raise ValueError(
                f"max_tokens must be in 64..={MAX_ALLOWED_TOKENS}, got {self.max_tokens}"
            )
        if not (0.0 <= self.prefix_ratio <= 0.8):
            raise ValueError(
                f"prefix_ratio must be in 0.0..=0.8, got {self.prefix_ratio}"
            )
        if self.timeout_s <= 0:
            raise ValueError(f"timeout_s must be > 0, got {self.timeout_s}")

    @classmethod
    def from_env(
        cls,
        *,
        norma_bin: str | None = None,
        data_dir: Path | None = None,
        space_id: str | None = None,
        max_tokens: int | None = None,
        return_raw: bool | None = None,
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
        return cls(
            norma_bin=norma_bin or os.environ.get("NORMA_BIN", "norma"),
            data_dir=data_dir,
            space_id=space_id or os.environ.get("NORMA_AMB_SPACE", "amb"),
            max_tokens=env_max_tokens,
            return_raw=env_return_raw,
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


def _extract_documents_from_compile_payload(payload: dict[str, Any]) -> list[Document]:
    """Parse structured documents from a Norma mem_compile payload."""
    docs: list[Document] = []

    raw_items = payload.get("documents") or payload.get("items") or payload.get("hits")
    if isinstance(raw_items, list):
        for idx, item in enumerate(raw_items):
            if not isinstance(item, dict):
                continue
            content = str(item.get("content") or item.get("text") or item.get("value") or "").strip()
            if not content:
                continue
            doc_id = str(item.get("doc_id") or item.get("atom_id") or f"doc-{idx}")
            ts = item.get("timestamp") or item.get("date") or item.get("event_date")
            iso = extract_iso_date(ts)
            score_val = item.get("score", item.get("score_milli", 0.0))
            try:
                score = float(score_val)
            except (TypeError, ValueError):
                score = 0.0
            docs.append(
                Document(
                    doc_id=doc_id,
                    content=content,
                    timestamp=iso,
                    session_id=item.get("session_id"),
                    role=item.get("role"),
                    score=score,
                    metadata={
                        k: v
                        for k, v in item.items()
                        if k not in ("doc_id", "content", "text", "value", "timestamp", "score")
                    },
                )
            )
        if docs:
            return docs

    full_text = str(payload.get("full_text") or payload.get("text") or "").strip()
    if not full_text:
        return docs

    for idx, line in enumerate(full_text.splitlines()):
        stripped = line.strip()
        if (
            not stripped
            or stripped.startswith("===")
            or stripped.startswith("---")
            or _FRAME_TAG_LINE_RE.match(stripped)
        ):
            continue
        docs.append(
            Document(
                doc_id=f"line-{idx}",
                content=stripped,
                timestamp=None,
            )
        )
    return docs


class NormaMemoryProvider:
    """Fair AMB MemoryProvider backed by Norma MCP over stdio."""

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
        self._data_dir.mkdir(parents=True, exist_ok=True)
        self._command = (
            list(command_override)
            if command_override is not None
            else [
                self.config.norma_bin,
                "--data-dir",
                str(self._data_dir),
                "mcp",
                "--harness",
                self.config.harness,
                "--agent",
                self.config.agent,
                "--session",
                self.config.session,
            ]
        )
        self._process_factory = process_factory
        self._proc: NormaMcpProcess | None = None
        self._initialized = False

    def _ensure_started(self) -> NormaMcpProcess:
        if self._proc is None:
            if self._process_factory is not None:
                self._proc = self._process_factory(
                    self._command, self._data_dir, self.config.timeout_s
                )
            else:
                self._proc = NormaMcpProcess(
                    self._command,
                    work_dir=self._data_dir,
                    timeout_s=self.config.timeout_s,
                )
            self._proc.start()
        if not self._initialized:
            self._proc.initialize()
            self._initialized = True
        return self._proc

    def add_documents(
        self,
        documents: Sequence[Document],
        *,
        space_id: str | None = None,
    ) -> int:
        proc = self._ensure_started()
        target_space = space_id or self.config.space_id
        inserted = 0
        for idx, doc in enumerate(documents):
            formatted = format_document_content(doc.content, doc.timestamp)
            subject = f"session:{doc.session_id or 'default'}:{doc.role or 'user'}"
            args: dict[str, Any] = {
                "space_id": target_space,
                "kind": "state",
                "subject": subject,
                "slot": f"doc_{doc.doc_id or idx}",
                "value": formatted,
                "witness_kind": "tool_receipt",
                "evidence_ref": f"amb:{doc.doc_id or idx}",
            }
            proc.call_tool("mem_assert", args)
            inserted += 1
        return inserted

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
        args: dict[str, Any] = {
            "space_id": space_id or self.config.space_id,
            "query": query,
            "max_tokens": effective_budget,
            "prefix_ratio": self.config.prefix_ratio,
            "max_compile_rounds": self.config.max_compile_rounds,
            "auto_deref_blobs": self.config.auto_deref_blobs,
        }
        if question_date is not None and question_date.strip():
            iso = extract_iso_date(question_date)
            args["question_date"] = iso or question_date.strip()
        if reference_timestamp_ms is not None:
            args["reference_timestamp_ms"] = int(reference_timestamp_ms)

        payload = proc.call_tool("mem_compile", args)
        latency_ms = (time.monotonic() - t0) * 1000.0

        parsed_docs = _extract_documents_from_compile_payload(payload)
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

        return SearchResult(
            documents=packed_docs,
            raw_response=raw_response,
            retrieval_tokens=retrieval_tokens,
            latency_ms=latency_ms,
            metadata={
                "space_id": args["space_id"],
                "budget_tokens": effective_budget,
                "return_raw": self.config.return_raw,
            },
        )

    def close(self) -> None:
        if self._proc is not None:
            self._proc.close()
            self._proc = None
        self._initialized = False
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
        NormaUdsAmbProvider,
        slice_document_exact,
    )
except ImportError:
    from norma_uds_amb import (  # type: ignore[no-redef]
        DEFAULT_DURABILITY,
        DEFAULT_MAX_SHARDS,
        DEFAULT_UDS_BATCH_MAX_BYTES,
        DEFAULT_UDS_BATCH_MAX_ITEMS,
        NormaUdsAmbProvider,
        slice_document_exact,
    )
