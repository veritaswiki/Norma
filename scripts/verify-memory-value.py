#!/usr/bin/env python3
import argparse
import json
import math
import os
import queue
import random
import re
import subprocess
import sys
import tempfile
import threading

QUESTIONS = [
    ("artifact", "retention", "How long are build outputs kept?", "构建产物保留多久"),
    ("gateway", "timeout", "How long before the front door gives up?", "网关超时时间"),
    ("replica", "region", "Where is the standby copy located?", "副本区域"),
    ("database", "backup", "When is the data store copied for recovery?", "数据库备份"),
    ("runner", "concurrency", "How many jobs can execute simultaneously?", "运行器并发数"),
    ("cache", "eviction", "How do we discard old hot entries?", "缓存淘汰"),
    ("log", "rotation", "When are diagnostic files rolled over?", "日志轮转"),
    ("mail", "delivery", "Which channel sends outbound messages?", "邮件发送"),
    ("deploy", "approval", "Who signs off on production rollouts?", "部署审批"),
    ("payments", "retry", "How often do we repeat a failed charge?", "支付重试"),
    ("metrics", "sampling", "How often are measurements collected?", "指标采样"),
    ("session", "expiry", "When will a signed in user need to authenticate again?", "会话过期"),
]
DISTRACTOR_COUNT = 108
VERSION_COUNT = 6
MODES = ("exact", "anchor", "paraphrase", "translated")
BUDGETS = (256, 1024)
REQUIRED_TOOLS = ("mem_claim", "mem_project", "mem_deref", "mem_inspect")


class ProbeError(Exception):
    def __init__(self, code):
        super().__init__(code)
        self.code = code


def sanitized_env(root):
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": root,
        "TMPDIR": root,
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "NO_COLOR": "1",
        "PYTHONDONTWRITEBYTECODE": "1",
    }
    for name in ("XDG_CACHE_HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"):
        path = os.path.join(root, name.lower())
        os.makedirs(path, mode=0o700, exist_ok=True)
        env[name] = path
    return env


def run_cli(cmd, env, cwd, timeout, label):
    try:
        proc = subprocess.run(
            cmd, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, timeout=timeout, encoding="utf-8",
        )
    except subprocess.TimeoutExpired:
        raise ProbeError(label + "_timeout")
    except (OSError, UnicodeError):
        raise ProbeError(label + "_unrunnable")
    if proc.returncode != 0:
        raise ProbeError(label + "_failed")
    return proc.stdout


def validate_binary(path, env, cwd, timeout):
    if not os.path.isfile(path):
        raise ProbeError("binary_missing")
    if not os.access(path, os.X_OK):
        raise ProbeError("binary_not_executable")
    version = run_cli([path, "--version"], env, cwd, timeout, "binary_version").strip()
    if not re.fullmatch(r"norma [0-9]+\.[0-9]+\.[0-9]+", version):
        raise ProbeError("binary_version_invalid")
    return version


class McpSession:
    def __init__(self, binary, data_dir, env, cwd, timeout):
        self.binary = binary
        self.data_dir = data_dir
        self.env = env
        self.cwd = cwd
        self.timeout = timeout
        self.proc = None
        self.next_id = 0
        self.lines = queue.Queue()

    def __enter__(self):
        try:
            self.proc = subprocess.Popen(
                [self.binary, "--data-dir", self.data_dir, "mcp"],
                cwd=self.cwd,
                env=self.env,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
                bufsize=1,
            )
        except OSError:
            raise ProbeError("mcp_spawn_failed")
        threading.Thread(target=self._reader, daemon=True).start()
        try:
            self.rpc(
                "initialize",
                {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {"name": "localtest", "version": "2"},
                },
            )
        except Exception:
            self.abort()
            raise
        return self

    def _reader(self):
        try:
            for line in self.proc.stdout:
                self.lines.put(line)
        except Exception:
            pass
        finally:
            self.lines.put(None)

    def rpc(self, method, params):
        self.next_id += 1
        request = {"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params}
        try:
            self.proc.stdin.write(json.dumps(request, ensure_ascii=False) + "\n")
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError, ValueError):
            raise ProbeError("mcp_write_failed")
        try:
            line = self.lines.get(timeout=self.timeout)
        except queue.Empty:
            raise ProbeError("mcp_timeout")
        if line is None:
            raise ProbeError("mcp_eof")
        try:
            response = json.loads(line)
        except json.JSONDecodeError:
            raise ProbeError("mcp_bad_json")
        if not isinstance(response, dict) or response.get("id") != self.next_id:
            raise ProbeError("mcp_id_mismatch")
        if "error" in response or not isinstance(response.get("result"), dict):
            raise ProbeError("mcp_bad_response")
        return response["result"]

    def call_raw(self, name, arguments):
        result = self.rpc("tools/call", {"name": name, "arguments": arguments})
        if result.get("isError"):
            return False, None
        try:
            payload = json.loads(result["content"][0]["text"])
        except Exception:
            raise ProbeError("tool_payload_invalid")
        if not isinstance(payload, dict):
            raise ProbeError("tool_payload_invalid")
        return True, payload

    def call(self, name, **arguments):
        ok, payload = self.call_raw(name, arguments)
        if not ok:
            raise ProbeError("tool_call_failed")
        return payload

    def abort(self):
        if self.proc is not None:
            if self.proc.poll() is None:
                try:
                    self.proc.kill()
                except OSError:
                    pass
                try:
                    self.proc.wait(timeout=5)
                except Exception:
                    pass
            for stream in (self.proc.stdin, self.proc.stdout):
                if stream is not None:
                    try:
                        stream.close()
                    except OSError:
                        pass

    def close(self):
        if self.proc is None:
            return
        try:
            if self.proc.stdin is not None:
                self.proc.stdin.close()
        except OSError:
            pass
        try:
            returncode = self.proc.wait(timeout=self.timeout)
        except subprocess.TimeoutExpired:
            self.abort()
            raise ProbeError("mcp_close_timeout")
        if self.proc.stdout is not None:
            try:
                self.proc.stdout.close()
            except OSError:
                pass
        if returncode != 0:
            raise ProbeError("mcp_exit_nonzero")

    def __exit__(self, exc_type, exc, tb):
        if exc_type is None:
            self.close()
        else:
            self.abort()
        return False


def mem_claim(session, space, subject, key, value, causes=None, *, allow_reject=False):
    args = {
        "space": space,
        "slot": f"{subject}.{key}",
        "kind": "fact",
        "value": value,
        "trust": "verified", "source_role": "observation",
        "evidence": "run:check",
    }
    if causes:
        args["causes"] = list(causes)
    accepted, payload = session.call_raw("mem_claim", args)
    if allow_reject and not accepted:
        return None
    if not accepted or not isinstance(payload.get("claim"), dict) or not payload["claim"].get("id"):
        raise ProbeError("claim_payload_invalid")
    return payload["claim"]["id"]


def run_project_hits(binary, data_dir, space, query, env, cwd, timeout):
    cmd = [
        binary, "--data-dir", data_dir, "project",
        "--space", space, "--query", query, "--limit", "5", "--json",
    ]
    raw = run_cli(cmd, env, cwd, timeout, "project")
    try:
        hits = json.loads(raw)["hits"]
        out = []
        for hit in hits:
            payload = hit["claim"]["payload"]
            if isinstance(payload, dict) and isinstance(payload.get("fact"), dict):
                out.append(payload["fact"]["value"])
        return out
    except (KeyError, TypeError, ValueError):
        raise ProbeError("project_payload_invalid")


def mem_project(session, space, query, budget, *, include_evidence=False):
    args = {"space": space, "query": query, "max_tokens": budget}
    if include_evidence:
        args["include_evidence"] = True
    payload = session.call("mem_project", **args)
    text = payload.get("full_text")
    if not isinstance(text, str):
        raise ProbeError("project_payload_invalid")
    return payload


def make_data_dir(root, name):
    path = os.path.join(root, name)
    os.makedirs(path, mode=0o700, exist_ok=True)
    return path


def query_for(mode, subject, key, question, translated):
    return {
        "exact": subject + " " + key,
        "anchor": subject + " " + question,
        "paraphrase": question,
        "translated": translated,
    }[mode]


def run_retrieval(binary, root, env, timeout):
    data_dir = make_data_dir(root, "data-retrieval")
    items = [
        (subject, key, "result" + str(300 + i))
        for i, (subject, key, _, _) in enumerate(QUESTIONS)
    ]
    items += [
        ("widget" + str(i), "option" + str(i), "marker" + str(500 + i))
        for i in range(DISTRACTOR_COUNT)
    ]
    random.Random(42).shuffle(items)
    with McpSession(binary, data_dir, env, root, timeout) as session:
        listed = session.rpc("tools/list", {})
        tools = listed.get("tools")
        if not isinstance(tools, list):
            raise ProbeError("tools_payload_invalid")
        names = [tool.get("name") for tool in tools if isinstance(tool, dict)]
        if any(name not in names for name in REQUIRED_TOOLS):
            raise ProbeError("required_tools_missing")
        for subject, key, value in items:
            mem_claim(session, "qa", subject, key, value)
    try:
        import sqlite3

        con = sqlite3.connect(":memory:")
        con.execute("create virtual table m using fts5(s, k, v)")
        con.executemany("insert into m values (?,?,?)", items)
    except Exception:
        raise ProbeError("fts5_unavailable")
    targets = [
        (subject, key, question, translated, "result" + str(300 + i))
        for i, (subject, key, question, translated) in enumerate(QUESTIONS)
    ]
    retrieval = {}
    for mode in MODES:
        cli_hits = 0
        fts_hits = 0
        cli_indices = []
        fts_indices = []
        for i, (subject, key, question, translated, value) in enumerate(targets):
            query = query_for(mode, subject, key, question, translated)
            hits = run_project_hits(binary, data_dir, "qa", query, env, root, timeout)
            tokens = re.findall(r"\w+", query)
            match = " OR ".join('"' + token + '"' for token in tokens)
            try:
                rows = con.execute(
                    "select v from m where m match ? order by rank limit 5", (match,)
                )
                fts_values = [row[0] for row in rows]
            except Exception:
                raise ProbeError("fts5_query_failed")
            if value in hits:
                cli_hits += 1
                cli_indices.append(i)
            if value in fts_values:
                fts_hits += 1
                fts_indices.append(i)
        retrieval[mode] = {
            "denominator": len(targets),
            "cli": {
                "hits": cli_hits,
                "missed": len(targets) - cli_hits,
                "hit_indices": cli_indices,
            },
            "fts5_or_bm25": {
                "hits": fts_hits,
                "missed": len(targets) - fts_hits,
                "hit_indices": fts_indices,
            },
        }
    compile_metrics = {}
    with McpSession(binary, data_dir, env, root, timeout) as session:
        for budget in BUDGETS:
            per_mode = {}
            for mode in MODES:
                hits = 0
                all_values = 0
                for subject, key, question, translated, value in targets:
                    query = query_for(mode, subject, key, question, translated)
                    text = mem_project(session, "qa", query, budget)["full_text"]
                    if value in text:
                        hits += 1
                    all_values += sum(item[2] in text for item in items)
                per_mode[mode] = {
                    "denominator": len(targets),
                    "hits": hits,
                    "missed": len(targets) - hits,
                    "all_values": all_values,
                }
            compile_metrics[str(budget)] = per_mode
    return {
        "denominator": len(targets),
        "distractors": DISTRACTOR_COUNT,
        "retrieval": retrieval,
        "compile": compile_metrics,
    }


def score_recall(values, current, old_values):
    stale = set(values) & set(old_values)
    return {
        "latest_first": values[:1] == [current],
        "latest_only": values == [current],
        "missing_current": current not in values,
        "empty_hits": not values,
        "any_stale": bool(stale),
        "stale_total": len(stale),
    }


def run_versions(binary, root, env, timeout):
    data_dir = make_data_dir(root, "data-versions")
    all_values = []
    accepted = 0
    rejected = 0
    with McpSession(binary, data_dir, env, root, timeout) as session:
        for i, (subject, key, _, _) in enumerate(QUESTIONS):
            previous = None
            row = []
            for j in range(VERSION_COUNT):
                value = "release" + str(100 + 10 * i + j)
                row.append(value)
                causes = [previous] if previous else None
                previous = mem_claim(session, "versions", subject, key, value, causes=causes)
                if mem_claim(session, "plain", subject, key, value, allow_reject=True) is None:
                    rejected += 1
                else:
                    accepted += 1
            all_values.append(row)
    status = {}
    modes = {}
    with McpSession(binary, data_dir, env, root, timeout) as session:
        for space in ("versions", "plain"):
            payload = session.call("mem_inspect", space=space)
            counts = payload.get("counts")
            if not isinstance(counts, dict):
                raise ProbeError("inspect_payload_invalid")
            status[space] = {
                "active": int(counts.get("active", 0)),
                "contested": int(counts.get("contested", 0)),
                "historical": int(counts.get("historical", 0)),
                "superseded": int(counts.get("historical", 0)),
            }
        try:
            import sqlite3

            con = sqlite3.connect(":memory:")
            con.execute("create virtual table docs using fts5(s, k, v)")
            con.execute("create virtual table latest using fts5(s, k, v)")
            for i, (subject, key, _, _) in enumerate(QUESTIONS):
                for value in all_values[i]:
                    con.execute("insert into docs values(?,?,?)", (subject, key, value))
                    con.execute("delete from latest where s=? and k=?", (subject, key))
                    con.execute("insert into latest values(?,?,?)", (subject, key, value))
        except Exception:
            raise ProbeError("fts5_unavailable")
        mode_specs = (
            ("sqlite_append_history", "sqlite", "docs"),
            ("sqlite_latest_only", "sqlite", "latest"),
            ("cli_explicit_supersede", "cli", "versions"),
            ("cli_uncaused_duplicates", "cli", "plain"),
        )
        for mode_name, source, target in mode_specs:
            record = {
                "denominator": len(QUESTIONS),
                "versions_per_key": VERSION_COUNT,
                "latest_first": 0,
                "latest_only": 0,
                "missing_current": 0,
                "empty_hits": 0,
                "any_stale": 0,
                "stale_total": 0,
            }
            if source == "cli":
                record.update(
                    {
                        "compile_contains_new": 0,
                        "compile_contains_old": 0,
                        "compile_payload_correct_only": 0,
                        "compile_flags": 0,
                        "arbitration_hints": 0,
                        "contested_values_in_report": 0,
                    }
                )
            for i, (subject, key, _, _) in enumerate(QUESTIONS):
                row = all_values[i]
                current = row[-1]
                query = subject + " " + key
                if source == "sqlite":
                    match = '"' + subject + '" AND "' + key + '"'
                    try:
                        rows = con.execute(
                            f"select v from {target} where {target} match ? order by rank,rowid desc limit 5",
                            (match,),
                        )
                        values = [entry[0] for entry in rows]
                    except Exception:
                        raise ProbeError("fts5_query_failed")
                else:
                    values = run_project_hits(binary, data_dir, target, query, env, root, timeout)
                scored = score_recall(values, current, row[:-1])
                for k, val in scored.items():
                    record[k] += int(val)
                if source == "cli":
                    proj = mem_project(session, target, query, 512, include_evidence=True)
                    text = proj["full_text"]
                    report = proj.get("evidence")
                    if not isinstance(report, dict):
                        raise ProbeError("evidence_report_missing")
                    arb_slots = report.get("arbitration_slots", [])
                    if arb_slots:
                        if report.get("sufficient") is not False or not any(
                            s.get("tip_count") == VERSION_COUNT for s in arb_slots
                        ):
                            raise ProbeError("invalid_arbitration_signal")
                        record["arbitration_hints"] += 1
                    if target == "plain":
                        serialized = json.dumps(report)
                        record["contested_values_in_report"] += int(any(v in serialized for v in row))
                    record["compile_contains_new"] += int(current in text)
                    record["compile_contains_old"] += int(any(old in text for old in row[:-1]))
                    record["compile_payload_correct_only"] += int(
                        current in text and all(old not in text for old in row[:-1])
                    )
                    record["compile_flags"] += int(
                        "CONTEST" in text.upper() or "CONFLICT" in text.upper()
                    )
            modes[mode_name] = record
        miss = mem_project(
            session, "plain", "absent unmatched", 512, include_evidence=True
        ).get("evidence") or {}
    return {
        "unrelated_conflicts": len(miss.get("arbitration_slots", [])),
        "denominator": len(QUESTIONS),
        "versions_per_key": VERSION_COUNT,
        "implicit_writes": {"accepted": accepted, "rejected": rejected},
        "status": status,
        "modes": modes,
    }


def build_result(version, retrieval, versions):
    n = retrieval["denominator"]
    modes = versions["modes"]
    status = versions["status"]
    explicit = modes["cli_explicit_supersede"]
    uncaused = modes["cli_uncaused_duplicates"]
    sqlite_latest = modes["sqlite_latest_only"]
    sqlite_append = modes["sqlite_append_history"]
    total_writes = n * VERSION_COUNT
    checks = {
        "exact_retrieval": retrieval["retrieval"]["exact"]["cli"]["hits"] == n,
        "explicit_supersede_current_only": (
            explicit["latest_only"] == n
            and explicit["missing_current"] == 0
            and explicit["any_stale"] == 0
            and explicit["stale_total"] == 0
            and explicit["compile_payload_correct_only"] == n
            and explicit["compile_contains_old"] == 0
            and explicit["compile_flags"] == 0
        ),
        "explicit_supersede_counts": (
            status["versions"].get("active") == n
            and status["versions"].get("historical") == total_writes - n
            and status["versions"].get("contested") == 0
        ),
        "uncaused_conflict_preserved": (
            versions["implicit_writes"]["accepted"] == total_writes
            and versions["implicit_writes"]["rejected"] == 0
            and status["plain"].get("active") == 0
            and status["plain"].get("contested") == total_writes
            and uncaused["latest_first"] == 0
            and uncaused["latest_only"] == 0
            and uncaused["any_stale"] == 0
            and uncaused["empty_hits"] == n
            and uncaused["compile_contains_old"] == 0
            and uncaused["compile_contains_new"] == 0
        ),
        "conflict_distinct_from_miss": (
            uncaused["arbitration_hints"] == n
            and explicit["arbitration_hints"] == 0
            and uncaused["contested_values_in_report"] == 0
            and versions["unrelated_conflicts"] == 0
        ),
        "sqlite_baseline_controls": (
            sqlite_latest["latest_first"] == n
            and sqlite_latest["latest_only"] == n
            and sqlite_latest["missing_current"] == 0
            and sqlite_latest["any_stale"] == 0
            and sqlite_latest["stale_total"] == 0
            and sqlite_append["latest_first"] == n
            and sqlite_append["latest_only"] == 0
            and sqlite_append["missing_current"] == 0
            and sqlite_append["any_stale"] == n
            and sqlite_append["stale_total"] == n * (min(VERSION_COUNT, 5) - 1)
        ),
    }
    failures = [name for name, ok in checks.items() if not ok]
    passed = not failures
    return {
        "ok": passed,
        "binary_version": version,
        "hard": {"passed": passed, "checks": checks, "failures": failures},
        "exploratory": {
            "note": "Synthetic retrieval only, not a QA accuracy rate. Only exact CLI hits are gated; other retrieval and compile counts are exploratory.",
            "denominator": n,
            "distractors": retrieval["distractors"],
            "retrieval": retrieval["retrieval"],
            "compile": retrieval["compile"],
        },
        "versions": versions,
    }


def print_human(result):
    hard = result["hard"]
    print(f"{result['binary_version']}: hard gates {'PASS' if hard['passed'] else 'FAIL'}")
    for name, ok in hard["checks"].items():
        print(f"  [{'PASS' if ok else 'FAIL'}] {name}")
    data = result["exploratory"]
    print(data["note"])
    print(f"Hits / {data['denominator']}   CLI@5  FTS5@5  project@256  project@1024")
    for name, row in data["retrieval"].items():
        scores = [data["compile"][str(budget)][name]["hits"] for budget in BUDGETS]
        print(
            f"{name:14} {row['cli']['hits']:5} {row['fts5_or_bm25']['hits']:7}"
            f" {scores[0]:11} {scores[1]:13}"
        )
    for name, row in result["versions"]["modes"].items():
        line = f"{name}: latest only={row['latest_only']}, stale={row['any_stale']}, empty={row['empty_hits']}"
        if "arbitration_hints" in row:
            line += f", opt-in arbitration hints={row['arbitration_hints']}"
        print(line)


def fail(code, json_mode):
    payload = {
        "ok": False,
        "error": code,
        "hard": {"passed": False, "failures": [code]},
    }
    if json_mode:
        print(json.dumps(payload, ensure_ascii=False, sort_keys=True))
    else:
        print(f"error: {code}", file=sys.stderr)
    return 1


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Verify memory value probes in an isolated temporary store (Norma v2)."
    )
    parser.add_argument("--bin", required=True, help="Path to the binary")
    parser.add_argument("--json", action="store_true", help="Emit JSON output")
    parser.add_argument(
        "--timeout", type=float, default=30.0, help="Per-operation timeout in seconds"
    )
    args = parser.parse_args(argv)
    binary = os.path.abspath(args.bin)
    try:
        timeout = float(args.timeout)
        if not math.isfinite(timeout) or timeout <= 0:
            raise ProbeError("invalid_timeout")
        with tempfile.TemporaryDirectory(prefix="memory-value-") as root:
            env = sanitized_env(root)
            version = validate_binary(binary, env, root, timeout)
            retrieval = run_retrieval(binary, root, env, timeout)
            versions = run_versions(binary, root, env, timeout)
            result = build_result(version, retrieval, versions)
    except ProbeError as exc:
        return fail(exc.code, args.json)
    except Exception:
        return fail("internal_failure", args.json)
    if args.json:
        print(json.dumps(result, ensure_ascii=False, sort_keys=True))
    else:
        print_human(result)
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
