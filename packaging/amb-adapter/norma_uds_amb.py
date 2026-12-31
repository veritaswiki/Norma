#!/usr/bin/env python3
"""Single-space bulk stdio MCP AMB MemoryProvider adapter for Norma v2.

Connects Norma v2's native stdio MCP server (`norma --data-dir <dir> mcp --durability bulk`)
to Agent Memory Benchmark (AMB) retrieval suites (`recall-eval`, `LegalBench-RAG`,
`PrecisionMemBench`) with:
- Single-space bulk ingestion via 32-item JSON-RPC 2.0 `mem_claim` batches.
- Exact verbatim span slicing (`unplaced_chars == 0`) with `d:{idx}.amb_{seq:08x}` slots.
- Deterministic `PrecisionMemBench` tag extraction and fuzzy trigram narrowing.
- Disk-backed stderr log redirection (`serve.stderr.log`) via `NormaMcpProcess` with zero `stderr=PIPE`.
- Per-stage ingest profiling (slice / RPC / batches / items / bytes).
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import time
from typing import Any

try:
    from .norma_mcp_proc import NormaMcpProcess, NormaProcessError
    from .norma_uds_assembly import (
        assemble_budgeted_slices,
        assemble_filtered_docs,
        assemble_plain_slices,
        resolve_narrow_any,
    )
    from .norma_uds_text import (
        DEFAULT_DURABILITY,
        DEFAULT_MAX_ATOM_TOKENS,
        DEFAULT_MAX_SHARDS,
        DEFAULT_UDS_BATCH_MAX_BYTES,
        DEFAULT_UDS_BATCH_MAX_ITEMS,
        AmbDocument,
        _BaseMemoryProvider,
        _CompactSliceIndex,
        _classify_state_tag,
        _extract_name_tags,
        _fits_norma_atom,
        _parse_query_timestamp,
        _resolve_norma_bin,
        _space_id_for_user,
        slice_document_exact,
    )
except ImportError:
    from norma_mcp_proc import (  # type: ignore[no-redef]
        NormaMcpProcess,
        NormaProcessError,
    )
    from norma_uds_assembly import (  # type: ignore[no-redef]
        assemble_budgeted_slices,
        assemble_filtered_docs,
        assemble_plain_slices,
        resolve_narrow_any,
    )
    from norma_uds_text import (  # type: ignore[no-redef]
        DEFAULT_DURABILITY,
        DEFAULT_MAX_ATOM_TOKENS,
        DEFAULT_MAX_SHARDS,
        DEFAULT_UDS_BATCH_MAX_BYTES,
        DEFAULT_UDS_BATCH_MAX_ITEMS,
        AmbDocument,
        _BaseMemoryProvider,
        _CompactSliceIndex,
        _classify_state_tag,
        _extract_name_tags,
        _fits_norma_atom,
        _parse_query_timestamp,
        _resolve_norma_bin,
        _space_id_for_user,
        slice_document_exact,
    )

__all__ = [
    "DEFAULT_DURABILITY",
    "DEFAULT_MAX_SHARDS",
    "DEFAULT_UDS_BATCH_MAX_BYTES",
    "DEFAULT_UDS_BATCH_MAX_ITEMS",
    "NormaBatchAmbProvider",
    "NormaUdsAmbProvider",
    "_CompactSliceIndex",
    "slice_document_exact",
]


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
    raise ValueError(f"durability must be normal|full|bulk, got {raw!r}")


class NormaUdsAmbProvider(_BaseMemoryProvider):
    """Single-space bulk MCP AMB MemoryProvider for zero-LLM & RAG suites."""

    name = "norma"
    description = "Norma v2 local Causal-DAG memory engine (single-space bulk MCP)"
    kind = "local"
    provider = "norma"
    variant = "v2-mcp-bulk-single-space"
    concurrency = 4
    supports_filters = True

    def __init__(
        self,
        *,
        norma_bin: str | Path | None = None,
        durability: str | None = None,
        recall_mode: str | None = None,
        max_atom_tokens: int = DEFAULT_MAX_ATOM_TOKENS,
        batch_max_items: int = DEFAULT_UDS_BATCH_MAX_ITEMS,
        batch_max_bytes: int = DEFAULT_UDS_BATCH_MAX_BYTES,
        max_shards: int = DEFAULT_MAX_SHARDS,
        return_raw: bool = False,
        timeout_s: float = 120.0,
    ) -> None:
        self._norma_bin = (
            _resolve_norma_bin(norma_bin) if norma_bin is not None else None
        )
        raw_dur = (
            durability
            or os.environ.get("NORMA_AMB_DURABILITY", DEFAULT_DURABILITY).strip()
            or DEFAULT_DURABILITY
        )
        self._durability = _normalize_durability(raw_dur)
        raw_mode = (
            recall_mode
            or os.environ.get("NORMA_AMB_RECALL_MODE", "mcp").strip().lower()
            or "mcp"
        )
        if raw_mode == "uds" or raw_mode == "auto":
            raw_mode = "mcp"
        if raw_mode not in ("mcp", "cli"):
            raise ValueError(f"recall_mode must be mcp|cli|auto, got {recall_mode!r}")
        self._recall_mode = raw_mode
        self._max_atom_tokens = max_atom_tokens
        self._batch_max_items = max(
            1, min(batch_max_items, DEFAULT_UDS_BATCH_MAX_ITEMS)
        )
        self._batch_max_bytes = max(
            8 * 1024, min(batch_max_bytes, DEFAULT_UDS_BATCH_MAX_BYTES)
        )
        if (
            isinstance(max_shards, bool)
            or not isinstance(max_shards, int)
            or max_shards != 1
        ):
            raise ValueError(
                "NormaUdsAmbProvider only supports single-space ingestion "
                f"(max_shards=1), got {max_shards!r}"
            )
        self._max_shards = max_shards
        self._return_raw = return_raw
        self._timeout_s = timeout_s

        self._store_dir: Path | None = None
        self._owns_store_dir = False
        self._mcp_lock = threading.Lock()
        self._mcp_proc: NormaMcpProcess | None = None
        self._active_recall_transport = self._recall_mode

        self._docs: dict[str, dict[str, Any]] = {}
        self._doc_chunks: dict[str, list[tuple[int, int]]] = {}
        self._atom_to_slice = _CompactSliceIndex()
        self._space_tag_vocab: dict[str, set[str]] = {}
        self._user_shards: dict[str, list[str]] = {}
        self._next_doc_idx = 0
        self.last_ingest_profile: dict[str, Any] = {}

    def _bin_path(self) -> Path:
        if self._norma_bin is None:
            self._norma_bin = _resolve_norma_bin()
        return self._norma_bin

    def build_mcp_command(self, store_dir: Path) -> list[str]:
        return [
            str(self._bin_path()),
            "--data-dir",
            str(store_dir),
            "mcp",
            "--durability",
            self._durability,
        ]

    def build_serve_command(
        self, store_dir: Path, sock_path: Path | None = None
    ) -> list[str]:
        del sock_path
        return self.build_mcp_command(store_dir)

    def prepare(
        self,
        store_dir: Path,
        unit_ids: set[str] | None = None,
        reset: bool = True,
    ) -> None:
        del unit_ids
        self._stop_mcp()
        target = Path(store_dir)
        if reset and target.exists():
            shutil.rmtree(target, ignore_errors=True)
        target.mkdir(mode=0o700, parents=True, exist_ok=True)
        try:
            target.chmod(0o700)
        except OSError:
            pass
        self._store_dir = target
        self._owns_store_dir = False
        self._reset_registry()

    def cleanup(self) -> None:
        self._stop_mcp()
        if self._owns_store_dir and self._store_dir is not None:
            shutil.rmtree(self._store_dir, ignore_errors=True)
            self._store_dir = None
            self._owns_store_dir = False

    def _reset_registry(self) -> None:
        self._docs.clear()
        self._doc_chunks.clear()
        self._atom_to_slice.clear()
        self._space_tag_vocab.clear()
        self._user_shards.clear()
        self._next_doc_idx = 0
        self._active_recall_transport = self._recall_mode

    def _ensure_store_dir(self) -> Path:
        if self._store_dir is None:
            self._store_dir = Path(tempfile.mkdtemp(prefix="norma-v2-amb-"))
            self._owns_store_dir = True
        return self._store_dir

    def _start_mcp(self) -> NormaMcpProcess:
        to_close: list[NormaMcpProcess] = []
        try:
            with self._mcp_lock:
                if self._mcp_proc is not None:
                    if self._mcp_proc.is_alive():
                        return self._mcp_proc
                    to_close.append(self._mcp_proc)
                    self._mcp_proc = None
                store_dir = self._ensure_store_dir()
                proc = NormaMcpProcess(
                    self.build_mcp_command(store_dir),
                    work_dir=store_dir,
                    timeout_s=self._timeout_s,
                )
                try:
                    proc.start()
                    proc.initialize()
                except Exception:
                    to_close.append(proc)
                    raise
                self._mcp_proc = proc
                return proc
        finally:
            for stale in to_close:
                stale.close()

    def _stop_mcp(self, expected: NormaMcpProcess | None = None) -> None:
        with self._mcp_lock:
            if expected is not None and self._mcp_proc is not expected:
                return
            proc = self._mcp_proc
            self._mcp_proc = None
        if proc is not None:
            proc.close()

    def _send_claim_batch(
        self, proc: NormaMcpProcess, batch_items: list[dict[str, Any]]
    ) -> list[dict[str, Any]]:
        calls = [("mem_claim", item) for item in batch_items]
        try:
            return proc.call_tools_batch(
                calls,
                max_batch_items=self._batch_max_items,
                max_batch_bytes=self._batch_max_bytes,
            )
        except NormaProcessError as exc:
            if _is_transport_error(proc, exc):
                self._stop_mcp(expected=proc)
            raise

    def ingest(self, documents: list[AmbDocument]) -> None:
        self._ensure_store_dir()
        if not documents:
            return

        t_total0 = time.perf_counter()
        proc = self._start_mcp()

        docs_by_space: dict[str, list[AmbDocument]] = {}
        for doc in documents:
            base_space = _space_id_for_user(doc.user_id)
            docs_by_space.setdefault(base_space, []).append(doc)

        slice_s = 0.0
        rpc_s = 0.0
        batches = 0
        total_items = 0
        total_bytes = 0
        per_batch: list[dict[str, Any]] = []

        def _flush_batch(target_space: str, batch_items: list[dict[str, Any]]) -> None:
            nonlocal rpc_s, batches
            if not batch_items:
                return
            t_rpc0 = time.perf_counter()
            self._send_claim_batch(proc, batch_items)
            dt_rpc = time.perf_counter() - t_rpc0
            rpc_s += dt_rpc
            batches += 1
            per_batch.append(
                {
                    "batch": batches,
                    "space": target_space,
                    "items": len(batch_items),
                    "cumulative_items": total_items,
                    "rpc_ms": round(dt_rpc * 1000.0, 2),
                }
            )
            if os.environ.get("NORMA_AMB_LOG_BATCHES") == "1":
                b = per_batch[-1]
                print(
                    f"  BATCH #{b['batch']} items={b['items']} "
                    f"cum={b['cumulative_items']} rpc_ms={b['rpc_ms']}",
                    flush=True,
                )

        for base_space, space_docs in docs_by_space.items():
            shards = self._user_shards.setdefault(base_space, [])
            if base_space not in shards:
                shards.append(base_space)

            pending_batch: list[dict[str, Any]] = []
            pending_bytes = 2

            for doc in space_docs:
                doc_idx = self._next_doc_idx
                self._next_doc_idx += 1
                t_sl0 = time.perf_counter()
                text = doc.content or ""
                doc_key = f"{base_space}\x00{doc.id}"
                date_str, _ts_ms = _parse_query_timestamp(doc.timestamp)
                tags: set[str] = set(doc.tags or [])
                tags.add(_classify_state_tag(text))
                tags.update(_extract_name_tags(text))
                self._space_tag_vocab.setdefault(base_space, set()).update(tags)

                spans = slice_document_exact(text, max_atom_tokens=self._max_atom_tokens)
                self._docs[doc_key] = {
                    "id": doc.id,
                    "user_id": doc.user_id,
                    "space_id": base_space,
                    "content": text,
                    "timestamp": doc.timestamp,
                    "tags": tags,
                }
                self._doc_chunks[doc_key] = spans

                for chunk_idx, (start, end) in enumerate(spans):
                    slice_text = text[start:end]
                    atom_id = self._atom_to_slice.append(doc_key, chunk_idx)

                    indexed_value = slice_text
                    if date_str and date_str not in slice_text:
                        candidate = f"[{date_str}] {slice_text}"
                        if _fits_norma_atom(candidate, self._max_atom_tokens + 15):
                            indexed_value = candidate

                    item: dict[str, Any] = {
                        "space": base_space,
                        "slot": f"d:{doc_idx}.{atom_id}",
                        "kind": "fact",
                        "value": indexed_value,
                        "trust": "verified",
                        "source_role": "observation",
                        "evidence": f"amb:{doc_idx}",
                    }

                    est_bytes = len(indexed_value.encode("utf-8")) + 220
                    if pending_batch and (
                        len(pending_batch) >= self._batch_max_items
                        or pending_bytes + est_bytes > self._batch_max_bytes
                    ):
                        slice_s += time.perf_counter() - t_sl0
                        _flush_batch(base_space, pending_batch)
                        pending_batch = []
                        pending_bytes = 2
                        t_sl0 = time.perf_counter()

                    pending_batch.append(item)
                    pending_bytes += est_bytes
                    total_items += 1
                    total_bytes += len(indexed_value.encode("utf-8"))

                slice_s += time.perf_counter() - t_sl0

            if pending_batch:
                _flush_batch(base_space, pending_batch)

        if self._recall_mode == "cli":
            self._active_recall_transport = "cli"
            self._stop_mcp()
        else:
            self._active_recall_transport = "mcp"

        total_s = time.perf_counter() - t_total0
        self.last_ingest_profile = {
            "durability": self._durability,
            "spaces": len(docs_by_space),
            "shards_per_space": {sp: len(sh) for sp, sh in self._user_shards.items()},
            "batches": batches,
            "total_items": total_items,
            "total_bytes": total_bytes,
            "total_s": round(total_s, 3),
            "slice_s": round(slice_s, 3),
            "rpc_s": round(rpc_s, 3),
            "per_batch": per_batch,
        }

    def retrieve(
        self,
        query: str,
        k: int = 10,
        user_id: str | None = None,
        query_timestamp: str | None = None,
        filters: dict[str, Any] | None = None,
    ) -> tuple[list[AmbDocument], dict[str, Any] | None]:
        self._ensure_store_dir()
        if not (query or "").strip() or k <= 0:
            return [], None
        space_id = _space_id_for_user(user_id)
        if space_id not in self._space_tag_vocab and not self._docs:
            return [], None

        f = filters or {}
        max_tokens = f.get("max_tokens")
        has_tag_filters = any(
            f.get(key) for key in ("any", "all", "none", "narrow", "narrow_any")
        )

        resolved_narrow_leaves: list[set[str]] | None = None
        recall_query = query
        if has_tag_filters:
            vocab = self._space_tag_vocab.get(space_id, set())
            resolved_narrow_leaves, extra_terms = resolve_narrow_any(f, vocab)
            if extra_terms:
                recall_query = f"{query} {' '.join(sorted(extra_terms))}"

        del query_timestamp
        if has_tag_filters:
            recall_limit = min(256, max(k * 8, 64))
        elif max_tokens is not None:
            recall_limit = min(256, max(k * 8, 96))
        else:
            recall_limit = min(256, max(k * 4, 32))

        shards = self._user_shards.get(space_id) or [space_id]
        merged_hits: list[dict[str, Any]] = []
        last_raw: dict[str, Any] = {}
        for shard_space in shards:
            raw_resp = self._call_norma_project(
                space_id=shard_space,
                query=recall_query,
                limit=recall_limit,
            )
            last_raw = raw_resp
            shard_hits = raw_resp.get("hits")
            if isinstance(shard_hits, list):
                merged_hits.extend(
                    h for h in shard_hits if isinstance(h, dict)
                )
        if len(shards) > 1:
            merged_hits.sort(
                key=lambda h: int(h.get("score_milli", 0)), reverse=True
            )
        raw_out = last_raw if self._return_raw else None

        if has_tag_filters:
            docs = assemble_filtered_docs(
                hits=merged_hits,
                atom_to_slice=self._atom_to_slice,
                docs=self._docs,
                space_id=space_id,
                user_id=user_id,
                k=k,
                filters=f,
                resolved_narrow_leaves=resolved_narrow_leaves,
            )
            return docs, raw_out

        if max_tokens is not None:
            docs = assemble_budgeted_slices(
                hits=merged_hits,
                atom_to_slice=self._atom_to_slice,
                docs=self._docs,
                doc_chunks=self._doc_chunks,
                space_id=space_id,
                user_id=user_id,
                k=k,
                max_tokens=int(max_tokens),
            )
            return docs, raw_out

        docs = assemble_plain_slices(
            hits=merged_hits,
            atom_to_slice=self._atom_to_slice,
            docs=self._docs,
            doc_chunks=self._doc_chunks,
            space_id=space_id,
            user_id=user_id,
            k=k,
        )
        return docs, raw_out

    def _call_norma_project_cli(
        self,
        *,
        space_id: str,
        query: str,
        limit: int,
        max_tokens: int = 4096,
    ) -> dict[str, Any]:
        store_dir = self._ensure_store_dir()
        cmd = [
            str(self._bin_path()),
            "--data-dir",
            str(store_dir),
            "project",
            "--space",
            space_id,
            "--query",
            query,
            "--limit",
            str(limit),
            "--max-tokens",
            str(max_tokens),
            "--json",
        ]
        proc_res = subprocess.run(
            cmd,
            check=False,
            capture_output=True,
            text=True,
            timeout=60,
        )
        if proc_res.returncode != 0:
            raise RuntimeError(
                f"norma project failed (code {proc_res.returncode}): {proc_res.stderr.strip()}"
            )
        return json.loads(proc_res.stdout)

    def _call_norma_project(
        self,
        *,
        space_id: str,
        query: str,
        limit: int,
    ) -> dict[str, Any]:
        if self._active_recall_transport == "mcp":
            proc = self._start_mcp()
            mcp_max_tokens = 4096 if self._return_raw else 64
            try:
                resp = proc.call_tool(
                    "mem_project",
                    {
                        "space": space_id,
                        "query": query,
                        "limit": limit,
                        "max_tokens": mcp_max_tokens,
                    },
                )
            except NormaProcessError as exc:
                if _is_transport_error(proc, exc):
                    self._stop_mcp(expected=proc)
                raise
            if resp.get("truncated"):
                return self._call_norma_project_cli(
                    space_id=space_id,
                    query=query,
                    limit=limit,
                )
            return resp

        return self._call_norma_project_cli(
            space_id=space_id,
            query=query,
            limit=limit,
        )


NormaBatchAmbProvider = NormaUdsAmbProvider
