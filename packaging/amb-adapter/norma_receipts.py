#!/usr/bin/env python3
"""Per-question JSONL receipt contract and summary helpers for Norma AMB."""

from __future__ import annotations

from dataclasses import dataclass, field
import hashlib
import json
import math
from pathlib import Path
from typing import Any, Sequence

RECEIPT_SCHEMA_VERSION = "norma-amb-receipt-v1"


@dataclass(frozen=True)
class TokenUsage:
    """Itemized token usage for one evaluated question."""

    retrieval: int
    prompt: int
    completion: int
    total: int | None = None

    def to_dict(self) -> dict[str, int]:
        resolved_total = (
            self.total
            if self.total is not None
            else self.retrieval + self.prompt + self.completion
        )
        return {
            "retrieval": int(self.retrieval),
            "prompt": int(self.prompt),
            "completion": int(self.completion),
            "total": int(resolved_total),
        }


@dataclass(frozen=True)
class QuestionReceipt:
    """Per-question JSONL receipt record."""

    dataset_snapshot_hash: str
    question_index: int
    question_id: str
    model_version: str
    prompt_version: str
    gate_config: dict[str, Any]
    raw_response_is_none: bool
    tokens: TokenUsage
    latency_ms: float
    error_count: int = 0
    retry_count: int = 0
    error_detail: str | None = None
    metadata: dict[str, Any] = field(default_factory=dict)

    def to_dict(self) -> dict[str, Any]:
        record: dict[str, Any] = {
            "schema_version": RECEIPT_SCHEMA_VERSION,
            "dataset_snapshot_hash": self.dataset_snapshot_hash,
            "question_index": int(self.question_index),
            "question_id": self.question_id,
            "model_version": self.model_version,
            "prompt_version": self.prompt_version,
            "gate_config": dict(self.gate_config),
            "raw_response_is_none": bool(self.raw_response_is_none),
            "tokens": self.tokens.to_dict(),
            "latency_ms": round(float(self.latency_ms), 3),
            "error_count": int(self.error_count),
            "retry_count": int(self.retry_count),
        }
        if self.error_detail is not None:
            record["error_detail"] = self.error_detail
        if self.metadata:
            record["metadata"] = dict(self.metadata)
        return record


def compute_dataset_hash(data: bytes | str | Path) -> str:
    """Compute canonical SHA-256 hex digest of a dataset snapshot."""
    h = hashlib.sha256()
    if isinstance(data, Path):
        with open(data, "rb") as fh:
            for chunk in iter(lambda: fh.read(65536), b""):
                h.update(chunk)
    elif isinstance(data, str):
        h.update(data.encode("utf-8"))
    else:
        h.update(data)
    return f"sha256:{h.hexdigest()}"


def compute_percentile(values: Sequence[float], pct: float) -> float:
    """Compute nearest-rank percentile (e.g. 50.0, 95.0) over non-empty values."""
    if not values:
        return 0.0
    ordered = sorted(float(v) for v in values)
    rank = max(1, math.ceil((pct / 100.0) * len(ordered)))
    return round(ordered[min(rank - 1, len(ordered) - 1)], 3)


def summarize_receipt_records(records: Sequence[dict[str, Any]]) -> dict[str, Any]:
    """Aggregate p50/p95 latency, itemized tokens, fairness, and error/retry stats."""
    latencies = [float(r.get("latency_ms", 0.0)) for r in records]
    tok_retrieval = sum(int(r.get("tokens", {}).get("retrieval", 0)) for r in records)
    tok_prompt = sum(int(r.get("tokens", {}).get("prompt", 0)) for r in records)
    tok_completion = sum(int(r.get("tokens", {}).get("completion", 0)) for r in records)
    tok_total = sum(int(r.get("tokens", {}).get("total", 0)) for r in records)
    total_errors = sum(int(r.get("error_count", 0)) for r in records)
    total_retries = sum(int(r.get("retry_count", 0)) for r in records)
    all_raw_none = all(bool(r.get("raw_response_is_none", False)) for r in records)
    hashes = sorted(
        {
            str(r.get("dataset_snapshot_hash", ""))
            for r in records
            if r.get("dataset_snapshot_hash")
        }
    )

    return {
        "schema_version": RECEIPT_SCHEMA_VERSION,
        "count": len(records),
        "dataset_snapshot_hashes": hashes,
        "raw_response_is_none_all": all_raw_none,
        "tokens": {
            "retrieval": tok_retrieval,
            "prompt": tok_prompt,
            "completion": tok_completion,
            "total": tok_total,
        },
        "latency_p50_ms": compute_percentile(latencies, 50.0),
        "latency_p95_ms": compute_percentile(latencies, 95.0),
        "error_count": total_errors,
        "retry_count": total_retries,
    }


def summarize_jsonl(path: Path) -> dict[str, Any]:
    """Read a JSONL receipt file and return its aggregate summary."""
    records: list[dict[str, Any]] = []
    with open(path, "r", encoding="utf-8") as fh:
        for line in fh:
            stripped = line.strip()
            if stripped:
                records.append(json.loads(stripped))
    return summarize_receipt_records(records)


class ReceiptWriter:
    """Append-only JSONL writer enforcing the Norma AMB receipt contract."""

    def __init__(self, path: Path, *, require_fair: bool = True) -> None:
        self.path = Path(path)
        self.require_fair = require_fair
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self._records: list[dict[str, Any]] = []

    def append(self, receipt: QuestionReceipt) -> dict[str, Any]:
        if self.require_fair and not receipt.raw_response_is_none:
            raise ValueError(
                f"fairness contract violation on question_index={receipt.question_index}: "
                "raw_response_is_none must be True"
            )
        record = receipt.to_dict()
        with open(self.path, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n")
        self._records.append(record)
        return record

    def summary(self) -> dict[str, Any]:
        return summarize_receipt_records(self._records)
