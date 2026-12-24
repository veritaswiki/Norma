#!/usr/bin/env python3
"""Single-space BulkIngest UDS AMB MemoryProvider adapter for Norma.

Connects Norma's local NORM/1-BIN UDS daemon (`norma --durability bulk-ingest serve --uds`)
to Agent Memory Benchmark (AMB) retrieval suites (`recall-eval`, `LegalBench-RAG`,
`PrecisionMemBench`) with:
- Single-space bulk ingestion by default (8,192 items / 12 MiB UDS batches, eliminating
  2,048-slice sharding across hundreds of spaces).
- Exact verbatim span slicing (`unplaced_chars == 0`) with `_t{NNN}` sibling tile slots.
- Deterministic `PrecisionMemBench` tag extraction and fuzzy trigram narrowing.
- Disk-backed stderr log redirection (`serve_uds.stderr.log`) with zero `stderr=PIPE`.
- Per-stage ingest profiling (slice / RPC / server ingest / SOA rebuilds / checkpoints).
"""

from __future__ import annotations

import hashlib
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
    from .norma_uds_assembly import (
        assemble_budgeted_slices,
        assemble_filtered_docs,
        assemble_plain_slices,
        resolve_narrow_any,
    )
    from .norma_uds_text import (
        DEFAULT_AUTO_CLI_SLICE_LIMIT,
        DEFAULT_DURABILITY,
        DEFAULT_MAX_ATOM_TOKENS,
        DEFAULT_MAX_SHARDS,
        DEFAULT_UDS_BATCH_MAX_BYTES,
        DEFAULT_UDS_BATCH_MAX_ITEMS,
        UDS_OPCODE_ASSERT_BATCH,
        UDS_OPCODE_PING,
        UDS_OPCODE_RECALL,
        UDS_OPCODE_SHUTDOWN,
        AmbDocument,
        _BaseMemoryProvider,
        _CompactSliceIndex,
        _classify_state_tag,
        _extract_name_tags,
        _fits_norma_atom,
        _parse_query_timestamp,
        _resolve_norma_bin,
        _space_id_for_user,
        _uds_call,
        slice_document_exact,
    )
except ImportError:
    from norma_uds_assembly import (  # type: ignore[no-redef]
        assemble_budgeted_slices,
        assemble_filtered_docs,
        assemble_plain_slices,
        resolve_narrow_any,
    )
    from norma_uds_text import (  # type: ignore[no-redef]
        DEFAULT_AUTO_CLI_SLICE_LIMIT,
        DEFAULT_DURABILITY,
        DEFAULT_MAX_ATOM_TOKENS,
        DEFAULT_MAX_SHARDS,
        DEFAULT_UDS_BATCH_MAX_BYTES,
        DEFAULT_UDS_BATCH_MAX_ITEMS,
        UDS_OPCODE_ASSERT_BATCH,
        UDS_OPCODE_PING,
        UDS_OPCODE_RECALL,
        UDS_OPCODE_SHUTDOWN,
        AmbDocument,
        _BaseMemoryProvider,
        _CompactSliceIndex,
        _classify_state_tag,
        _extract_name_tags,
        _fits_norma_atom,
        _parse_query_timestamp,
        _resolve_norma_bin,
        _space_id_for_user,
        _uds_call,
        slice_document_exact,
    )

__all__ = [
    "DEFAULT_DURABILITY",
    "DEFAULT_MAX_SHARDS",
    "DEFAULT_UDS_BATCH_MAX_BYTES",
    "DEFAULT_UDS_BATCH_MAX_ITEMS",
    "NormaUdsAmbProvider",
    "_CompactSliceIndex",
    "slice_document_exact",
]


class NormaUdsAmbProvider(_BaseMemoryProvider):
    """Single-space BulkIngest UDS AMB MemoryProvider for zero-LLM & RAG suites."""

    name = "norma"
    description = "Norma local epistemic memory engine (single-space BulkIngest UDS)"
    kind = "local"
    provider = "norma"
    variant = "uds-bulk-single-space"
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
    ) -> None:
        self._norma_bin = _resolve_norma_bin(norma_bin) if norma_bin is not None else None
        self._durability = (
            durability
            or os.environ.get("NORMA_AMB_DURABILITY", DEFAULT_DURABILITY).strip()
            or DEFAULT_DURABILITY
        )
        self._recall_mode = (
            recall_mode
            or os.environ.get("NORMA_AMB_RECALL_MODE", "auto").strip().lower()
            or "auto"
        )
        self._max_atom_tokens = max_atom_tokens
        self._batch_max_items = max(1, min(batch_max_items, DEFAULT_UDS_BATCH_MAX_ITEMS))
        self._batch_max_bytes = max(64 * 1024, min(batch_max_bytes, DEFAULT_UDS_BATCH_MAX_BYTES))
        if isinstance(max_shards, bool) or not isinstance(max_shards, int) or max_shards != 1:
            raise ValueError(
                "NormaUdsAmbProvider only supports single-space ingestion "
                f"(max_shards=1), got {max_shards!r}"
            )
        self._max_shards = max_shards
        self._return_raw = return_raw

        self._store_dir: Path | None = None
        self._owns_store_dir = False
        self._uds_lock = threading.Lock()
        self._uds_proc: subprocess.Popen[bytes] | None = None
        self._uds_sock: Path | None = None
        self._uds_stderr_file: Any = None
        self._uds_stderr_path: Path | None = None
        self._uds_req_id = 0
        self._start_timeout_s = 120.0
        self._active_recall_transport = "uds"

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

    def build_serve_command(self, store_dir: Path, sock_path: Path) -> list[str]:
        return [
            str(self._bin_path()),
            "--durability",
            self._durability,
            "--data-dir",
            str(store_dir),
            "serve",
            "--uds",
            str(sock_path),
            "--max-in-flight",
            "64",
        ]

    def prepare(
        self,
        store_dir: Path,
        unit_ids: set[str] | None = None,
        reset: bool = True,
    ) -> None:
        del unit_ids
        self._stop_uds()
        target = Path(store_dir)
        if reset and target.exists():
            shutil.rmtree(target, ignore_errors=True)
        target.mkdir(parents=True, exist_ok=True)
        self._store_dir = target
        self._owns_store_dir = False
        self._reset_registry()

    def cleanup(self) -> None:
        self._stop_uds()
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
        self._active_recall_transport = "cli" if self._recall_mode == "cli" else "uds"

    def _ensure_store_dir(self) -> Path:
        if self._store_dir is None:
            self._store_dir = Path(tempfile.mkdtemp(prefix="norma-uds-amb-"))
            self._owns_store_dir = True
        return self._store_dir

    def _next_req_id(self) -> int:
        with self._uds_lock:
            self._uds_req_id += 1
            return self._uds_req_id

    def _ping_telemetry(self, sock_path: Path) -> dict[str, Any]:
        status, resp = _uds_call(
            sock_path,
            UDS_OPCODE_PING,
            {},
            request_id=self._next_req_id(),
            timeout=10.0,
        )
        if status != 0:
            return {}
        return resp

    def _start_uds(self) -> Path:
        with self._uds_lock:
            if (
                self._uds_proc is not None
                and self._uds_proc.poll() is None
                and self._uds_sock is not None
            ):
                return self._uds_sock

            store_dir = self._ensure_store_dir()
            sock_hash = hashlib.blake2b(
                str(store_dir.resolve()).encode("utf-8"), digest_size=8
            ).hexdigest()
            sock_dir = Path("/tmp") / f"norma_amb_{os.getpid()}_{sock_hash}"
            sock_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
            sock_path = sock_dir / "n.sock"
            if sock_path.exists():
                sock_path.unlink()

            stderr_path = sock_dir / "serve_uds.stderr.log"
            stderr_file = open(stderr_path, "wb")
            proc: subprocess.Popen[bytes] | None = None
            try:
                cmd = self.build_serve_command(store_dir, sock_path)
                proc = subprocess.Popen(
                    cmd,
                    stdout=subprocess.DEVNULL,
                    stderr=stderr_file,
                )

                deadline = time.monotonic() + self._start_timeout_s
                ready = False
                while time.monotonic() < deadline:
                    if proc.poll() is not None:
                        stderr_file.close()
                        stderr_out = (
                            stderr_path.read_text(encoding="utf-8", errors="replace")
                            if stderr_path.exists()
                            else ""
                        )
                        raise RuntimeError(
                            f"norma serve exited prematurely (code {proc.returncode}): {stderr_out}"
                        )
                    if sock_path.exists():
                        try:
                            status, _ = _uds_call(
                                sock_path, UDS_OPCODE_PING, {}, request_id=1, timeout=2.0
                            )
                            if status == 0:
                                ready = True
                                break
                        except OSError:
                            pass
                    time.sleep(0.02)

                if not ready:
                    raise RuntimeError(f"Timed out waiting for norma UDS socket {sock_path}")
            except Exception:
                if proc is not None and proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait(timeout=5)
                try:
                    stderr_file.close()
                except OSError:
                    pass
                shutil.rmtree(sock_dir, ignore_errors=True)
                raise

            self._uds_proc = proc
            self._uds_sock = sock_path
            self._uds_stderr_file = stderr_file
            self._uds_stderr_path = stderr_path
            return sock_path

    def _stop_uds(self) -> None:
        with self._uds_lock:
            proc = self._uds_proc
            sock = self._uds_sock
            stderr_file = self._uds_stderr_file
            self._uds_proc = None
            self._uds_sock = None
            self._uds_stderr_file = None
            self._uds_stderr_path = None
            if sock is not None and proc is not None and proc.poll() is None:
                try:
                    self._uds_req_id += 1
                    _uds_call(
                        sock,
                        UDS_OPCODE_SHUTDOWN,
                        {},
                        request_id=self._uds_req_id,
                        timeout=5.0,
                    )
                except Exception:
                    pass
            if proc is not None:
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)
            if stderr_file is not None:
                try:
                    stderr_file.close()
                except OSError:
                    pass
            if sock is not None:
                try:
                    if sock.exists():
                        sock.unlink()
                    if sock.parent.exists() and sock.parent.name.startswith("norma_amb_"):
                        shutil.rmtree(sock.parent, ignore_errors=True)
                except OSError:
                    pass

    def ingest(self, documents: list[AmbDocument]) -> None:
        self._ensure_store_dir()
        if not documents:
            return

        t_total0 = time.perf_counter()
        sock_path = self._start_uds()
        ping_before = self._ping_telemetry(sock_path)
        rebuilds_before = int(ping_before.get("soa_meta_rebuilds", 0))
        ckpts_before = int(ping_before.get("checkpoints_completed", 0))

        docs_by_space: dict[str, list[AmbDocument]] = {}
        for doc in documents:
            base_space = _space_id_for_user(doc.user_id)
            docs_by_space.setdefault(base_space, []).append(doc)

        slice_s = 0.0
        rpc_s = 0.0
        server_ingest_s = 0.0
        batches = 0
        total_items = 0
        total_bytes = 0
        per_batch: list[dict[str, Any]] = []
        prev_rebuilds = rebuilds_before
        prev_ckpts = ckpts_before

        def _send_batch(target_space: str, batch_items: list[dict[str, Any]]) -> None:
            nonlocal rpc_s, server_ingest_s, batches, prev_rebuilds, prev_ckpts
            if not batch_items:
                return
            t_rpc0 = time.perf_counter()
            status, resp = _uds_call(
                sock_path,
                UDS_OPCODE_ASSERT_BATCH,
                {"space_id": target_space, "items": batch_items},
                request_id=self._next_req_id(),
                timeout=300.0,
            )
            dt_rpc = time.perf_counter() - t_rpc0
            if status != 0:
                raise RuntimeError(f"Norma AssertBatch failed (status={status}): {resp}")
            rpc_s += dt_rpc
            srv_ms = float(resp.get("elapsed_ms", 0.0))
            server_ingest_s += srv_ms / 1000.0
            batches += 1
            ping_cur = self._ping_telemetry(sock_path)
            cur_rebuilds = int(ping_cur.get("soa_meta_rebuilds", prev_rebuilds))
            cur_ckpts = int(ping_cur.get("checkpoints_completed", prev_ckpts))
            per_batch.append(
                {
                    "batch": batches,
                    "space": target_space,
                    "items": len(batch_items),
                    "cumulative_items": total_items,
                    "rpc_ms": round(dt_rpc * 1000.0, 2),
                    "server_ms": round(srv_ms, 2),
                    "soa_rebuilds_delta": cur_rebuilds - prev_rebuilds,
                    "checkpoints_delta": cur_ckpts - prev_ckpts,
                }
            )
            prev_rebuilds = cur_rebuilds
            prev_ckpts = cur_ckpts
            if os.environ.get("NORMA_AMB_LOG_BATCHES") == "1":
                b = per_batch[-1]
                print(
                    f"  BATCH #{b['batch']} items={b['items']} cum={b['cumulative_items']} "
                    f"rpc_ms={b['rpc_ms']} srv_ms={b['server_ms']} "
                    f"soa_rebuilds+={b['soa_rebuilds_delta']} ckpts+={b['checkpoints_delta']}",
                    flush=True,
                )

        for base_space, space_docs in docs_by_space.items():
            # Single-space by default (`max_shards == 1`). Stream 8,192-item / 12 MiB
            # batches directly into `base_space` under `--durability bulk-ingest`.
            shards = self._user_shards.setdefault(base_space, [])
            if base_space not in shards:
                shards.append(base_space)

            pending_batch: list[dict[str, Any]] = []
            pending_bytes = 0

            for doc in space_docs:
                doc_idx = self._next_doc_idx
                self._next_doc_idx += 1
                t_sl0 = time.perf_counter()
                text = doc.content or ""
                doc_key = f"{base_space}\x00{doc.id}"
                date_str, ts_ms = _parse_query_timestamp(doc.timestamp)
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
                        "space_id": base_space,
                        "kind": "state",
                        "subject": f"d:{doc_idx}",
                        "slot": f"c_t{chunk_idx:03d}",
                        "value": indexed_value,
                        "witness_kind": "tool_receipt",
                        "evidence_ref": f"amb:{doc_idx}",
                        "custom_atom_id": atom_id,
                    }
                    if ts_ms is not None:
                        item["now_ms"] = ts_ms

                    est_bytes = len(indexed_value.encode("utf-8")) + 220
                    if pending_batch and (
                        len(pending_batch) >= self._batch_max_items
                        or pending_bytes + est_bytes > self._batch_max_bytes
                    ):
                        slice_s += time.perf_counter() - t_sl0
                        _send_batch(base_space, pending_batch)
                        pending_batch = []
                        pending_bytes = 0
                        t_sl0 = time.perf_counter()

                    pending_batch.append(item)
                    pending_bytes += est_bytes
                    total_items += 1
                    total_bytes += len(indexed_value.encode("utf-8"))

                slice_s += time.perf_counter() - t_sl0

            if pending_batch:
                _send_batch(base_space, pending_batch)

        ping_after = self._ping_telemetry(sock_path)
        rebuilds_after = int(ping_after.get("soa_meta_rebuilds", prev_rebuilds))
        ckpts_after = int(ping_after.get("checkpoints_completed", prev_ckpts))

        total_slices = len(self._atom_to_slice)
        if self._recall_mode == "cli" or (
            self._recall_mode == "auto" and total_slices <= DEFAULT_AUTO_CLI_SLICE_LIMIT
        ):
            self._active_recall_transport = "cli"
            self._stop_uds()
        else:
            self._active_recall_transport = "uds"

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
            "server_ingest_s": round(server_ingest_s, 3),
            "rpc_overhead_s": round(max(0.0, rpc_s - server_ingest_s), 3),
            "soa_meta_rebuilds_before": rebuilds_before,
            "soa_meta_rebuilds_after": rebuilds_after,
            "soa_meta_rebuilds_delta": rebuilds_after - rebuilds_before,
            "checkpoints_before": ckpts_before,
            "checkpoints_after": ckpts_after,
            "checkpoints_delta": ckpts_after - ckpts_before,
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

        question_date, reference_ts_ms = _parse_query_timestamp(query_timestamp)
        if has_tag_filters:
            recall_limit = min(256, max(k * 8, 64))
        elif max_tokens is not None:
            recall_limit = min(256, max(k * 8, 96))
        else:
            recall_limit = min(256, max(k * 4, 32))

        shards = self._user_shards.get(space_id) or [space_id]
        recall_space_spec = ",".join(shards)
        raw_resp = self._call_norma_recall(
            space_id=recall_space_spec,
            query=recall_query,
            limit=recall_limit,
            question_date=question_date,
            reference_ts_ms=reference_ts_ms,
        )
        hits = raw_resp.get("hits") or []
        raw_out = raw_resp if self._return_raw else None

        if has_tag_filters:
            docs = assemble_filtered_docs(
                hits=hits,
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
                hits=hits,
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
            hits=hits,
            atom_to_slice=self._atom_to_slice,
            docs=self._docs,
            doc_chunks=self._doc_chunks,
            space_id=space_id,
            user_id=user_id,
            k=k,
        )
        return docs, raw_out

    def _call_norma_recall(
        self,
        *,
        space_id: str,
        query: str,
        limit: int,
        question_date: str | None,
        reference_ts_ms: int | None,
    ) -> dict[str, Any]:
        if self._active_recall_transport == "uds":
            sock_path = self._start_uds()
            payload: dict[str, Any] = {
                "space_id": space_id,
                "query": query,
                "limit": limit,
            }
            if question_date is not None:
                payload["question_date"] = question_date
            if reference_ts_ms is not None:
                payload["reference_timestamp_ms"] = reference_ts_ms
            status, resp = _uds_call(
                sock_path,
                UDS_OPCODE_RECALL,
                payload,
                request_id=self._next_req_id(),
                timeout=300.0,
            )
            if status != 0:
                raise RuntimeError(f"Norma UDS Recall failed (status={status}): {resp}")
            return resp

        store_dir = self._ensure_store_dir()
        cmd = [
            str(self._bin_path()),
            "--data-dir",
            str(store_dir),
            "recall",
            "--query",
            query,
            "--space",
            space_id,
            "--limit",
            str(limit),
            "--json",
        ]
        if question_date is not None:
            cmd.extend(["--question-date", question_date])
        if reference_ts_ms is not None:
            cmd.extend(["--reference-timestamp-ms", str(reference_ts_ms)])
        proc = subprocess.run(
            cmd,
            check=False,
            capture_output=True,
            text=True,
            timeout=60,
        )
        if proc.returncode != 0:
            raise RuntimeError(
                f"norma recall failed (code {proc.returncode}): {proc.stderr.strip()}"
            )
        return json.loads(proc.stdout)
