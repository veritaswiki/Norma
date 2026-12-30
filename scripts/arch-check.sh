#!/usr/bin/env bash
set -euo pipefail
umask 0077

ERRORS=0
fail() { echo "[ARCH-FAIL] $1"; ERRORS=$((ERRORS + 1)); }
pass() { echo "[ARCH-OK] $1"; }

strip_blood_comments_and_strings() {
  python3 -B - "$1" <<'PY'
import re, sys
from pathlib import Path
text = Path(sys.argv[1]).read_text(encoding="utf-8")
for lineno, raw in enumerate(text.splitlines(), 1):
    # Strip line comments and quoted strings conservatively for static boundary scanning.
    out = []
    i = 0
    n = len(raw)
    in_str = False
    while i < n:
        c = raw[i]
        if in_str:
            if c == "\\" and i + 1 < n:
                i += 2
                continue
            if c == '"':
                in_str = False
            i += 1
            continue
        if c == "/" and i + 1 < n and raw[i + 1] == "/":
            break
        if c == '"':
            in_str = True
            i += 1
            continue
        out.append(c)
        i += 1
    code = "".join(out)
    if code.strip():
        print(f"{lineno}:{code}")
PY
}

check_workspace_layout() {
  if [[ ! -f workspace.blood ]]; then
    fail "missing workspace.blood"
  elif ! grep -qE 'toolchain:[[:space:]]*"0\.0\.26"' workspace.blood; then
    fail "workspace.blood must pin toolchain 0.0.26"
  else
    pass "workspace.blood pinned to toolchain 0.0.26"
  fi

  if [[ -f Cargo.toml || -f Cargo.lock || -d crates ]]; then
    fail "obsolete Rust remnants (Cargo.toml / Cargo.lock / crates/) must not exist in Blood v2"
  else
    pass "zero Cargo.toml / Cargo.lock / crates/ remnants"
  fi

  if find packages -name 'compat_v04.blood' | grep -q .; then
    fail "forbidden legacy compat_v04.blood found in pure Option B workspace"
  else
    pass "zero compat_v04.blood legacy adapters (pure Option B)"
  fi

  local expected_pkgs=(norma_core norma_store norma_mcp norma_cli norma_eval)
  local pkg
  for pkg in "${expected_pkgs[@]}"; do
    if [[ ! -f "packages/$pkg/package.blood" ]]; then
      fail "missing packages/$pkg/package.blood"
    elif ! grep -qE "\"packages/$pkg\"" workspace.blood; then
      fail "workspace.blood missing member packages/$pkg"
    fi
  done
  local actual_count
  actual_count="$(find packages -mindepth 1 -maxdepth 1 -type d | wc -l)"
  if [[ "$actual_count" -ne 5 ]]; then
    fail "expected exactly 5 packages under packages/, found $actual_count"
  else
    pass "exact 5-package v2 workspace layout verified"
  fi
}

check_capability_lattice() {
  python3 -B - <<'PY' || ERRORS=$((ERRORS + 1))
import re, sys
from pathlib import Path

expected_caps = {
    "norma_core": [],
    "norma_store": [".Fs", ".Clock"],
    "norma_mcp": [".Fs", ".Clock", ".Stdio"],
    "norma_cli": [".Fs", ".Clock", ".Env", ".Stdio"],
    "norma_eval": [".Fs", ".Clock", ".Env", ".Stdio", ".Process"],
}
expected_test_caps = {
    "norma_core": [],
    "norma_store": [".Env"],
    "norma_mcp": [".Env"],
    "norma_cli": [],
    "norma_eval": [],
}
forbidden_caps = {".Net", ".Db", ".Random", ".Tty", ".Scheduler"}
errors = []

for pkg, want in expected_caps.items():
    mf = Path(f"packages/{pkg}/package.blood")
    text = mf.read_text(encoding="utf-8")
    m = re.search(r"(?m)^\s*caps:\s*\[([^\]]*)\]", text)
    if not m:
        errors.append(f"{mf}: missing explicit caps: [...] declaration")
        continue
    got = re.findall(r"\.[A-Za-z]+", m.group(1))
    if got != want:
        errors.append(f"{mf}: caps mismatch got={got} expected={want}")
    if any(c in forbidden_caps for c in got):
        errors.append(f"{mf}: forbidden capability in {got}")
    want_test = expected_test_caps[pkg]
    tm = re.search(r"(?m)^\s*test_caps:\s*\[([^\]]*)\]", text)
    if tm:
        got_test = re.findall(r"\.[A-Za-z]+", tm.group(1))
        if got_test != want_test:
            errors.append(f"{mf}: test_caps mismatch got={got_test} expected={want_test}")
        if any(c in forbidden_caps for c in got_test):
            errors.append(f"{mf}: forbidden capability in test_caps {got_test}")
    elif want_test:
        errors.append(f"{mf}: missing explicit test_caps: {want_test} declaration")
    if re.search(r"\ballow_ffi\b", text):
        errors.append(f"{mf}: allow_ffi is forbidden")
    if re.search(r"\.(Net|Db)\b", text):
        errors.append(f"{mf}: forbidden .Net/.Db capability reference")
    if pkg == "norma_cli":
        for block in re.findall(r"Dep\s*\{([^}]*)\}", text):
            nm = re.search(r'\bname:\s*"([^"]+)"', block)
            if nm and nm.group(1) == "norma_eval":
                errors.append(f"{mf}: norma_cli must never depend on norma_eval")
        if re.search(r'\bname:\s*"norma_eval"', text):
            errors.append(f"{mf}: norma_cli must never depend on norma_eval")

if errors:
    for e in errors:
        print(f"[ARCH-FAIL] {e}")
    sys.exit(1)
print("[ARCH-OK] Blood v2 capability lattice & norma_cli isolation enforced")
PY
}

check_external_deps() {
  python3 -B - <<'PY' || ERRORS=$((ERRORS + 1))
import re, sys
from pathlib import Path

allowed_ext = {"bitmap", "graph", "jsonrpc", "regex", "trie", "verify"}
allowed_ws = {"norma_core", "norma_store", "norma_mcp", "norma_cli", "norma_eval"}
errors = []

lock = Path("package.lock")
if not lock.is_file():
    errors.append("missing package.lock")
else:
    lock_text = lock.read_text(encoding="utf-8")
    lock_pkgs = set(re.findall(r'(?m)^\s*name:\s*"([^"]+)"', lock_text))
    extra = sorted(lock_pkgs - allowed_ext)
    if extra:
        errors.append(f"unexpected external package(s) in package.lock: {extra}")

for mf in sorted(Path("packages").glob("*/package.blood")):
    text = mf.read_text(encoding="utf-8")
    for block in re.findall(r"Dep\s*\{([^}]*)\}", text):
        nm = re.search(r'\bname:\s*"([^"]+)"', block)
        if not nm:
            errors.append(f"{mf}: Dep block missing name field: {block.strip()!r}")
            continue
        dep = nm.group(1)
        if dep not in allowed_ext and dep not in allowed_ws:
            errors.append(f"{mf}: forbidden dependency {dep!r}")
        if mf.parent.name == "norma_cli" and dep == "norma_eval":
            errors.append(f"{mf}: norma_cli must never depend on norma_eval")

if errors:
    for e in errors:
        print(f"[ARCH-FAIL] {e}")
    sys.exit(1)
print("[ARCH-OK] external dependency allowlist {bitmap, graph, jsonrpc, regex, trie, verify} enforced")
PY
}

check_zero_unsafe_ffi_and_hygiene() {
  local hits=""
  local f
  while IFS= read -r f; do
    local matched
    matched="$(strip_blood_comments_and_strings "$f" | grep -E '(^|[^[:alnum:]_])(unsafe|extern[[:space:]]+service|allow_ffi)([^[:alnum:]_]|$)|@ptr|std\.sys\.(Net|Db)\b|std\.os\.Libc\b' || true)"
    if [[ -n "$matched" ]]; then
      hits+="$f: $matched"$'\n'
    fi
  done < <(find packages -type f -name '*.blood' | sort)

  if [[ -n "$hits" ]]; then
    fail "forbidden unsafe/FFI/@ptr/Net/Db/Libc usage found:\n$hits"
  else
    pass "zero unsafe, zero @ptr/FFI, zero .Net/.Db/Libc across packages/"
  fi

  if grep -rniE 'openviking|rusqlite|libsqlite3|onnxruntime|fastembed' packages/ >/dev/null 2>&1; then
    fail "retired-system, SQLite, or neural/embedding reference found in packages/"
  else
    pass "zero SQLite, neural/embedding, or retired-system references in packages/"
  fi
}

check_mcp_schema_ssot() {
  python3 -B - <<'PY' || ERRORS=$((ERRORS + 1))
import re, sys
from pathlib import Path

srv = Path("packages/norma_mcp/v2_server.blood")
if not srv.is_file():
    print("[ARCH-FAIL] missing packages/norma_mcp/v2_server.blood")
    sys.exit(1)
text = srv.read_text(encoding="utf-8")
consts = dict(re.findall(r'pub\s+const\s+(TOOL_MEM_[A-Z0-9_]+)\s*:\s*str\s*=\s*"(mem_[a-z0-9_]+)"', text))
expected = {"mem_claim", "mem_project", "mem_deref", "mem_inspect"}
if set(consts.values()) != expected or len(consts) != 4:
    print(f"[ARCH-FAIL] MCP tool SSOT mismatch: found {sorted(consts.values())}, expected {sorted(expected)}")
    sys.exit(1)
print(f"[ARCH-OK] MCP 4-tool SSOT parity verified ({', '.join(sorted(consts.values()))})")
PY
}

report_sloc() {
  python3 -B - <<'PY'
from pathlib import Path

total_prod = 0
total_excl_eval = 0
for pkg in ("norma_core", "norma_store", "norma_mcp", "norma_cli", "norma_eval"):
    prod = 0
    tests = 0
    for f in sorted(Path(f"packages/{pkg}").glob("*.blood")):
        if f.name == "package.blood":
            continue
        sloc = sum(1 for ln in f.read_text(encoding="utf-8").splitlines() if ln.strip() and not ln.strip().startswith("//"))
        if f.name.endswith("_tests.blood") or f.name == "tests.blood":
            tests += sloc
        else:
            prod += sloc
    total_prod += prod
    if pkg != "norma_eval":
        total_excl_eval += prod
    print(f"[ARCH-SLOC] {pkg}: prod={prod} test={tests}")
print(f"[ARCH-SLOC] total_prod={total_prod} (excl_eval={total_excl_eval})")
PY
}

check_workspace_layout
check_capability_lattice
check_external_deps
check_zero_unsafe_ffi_and_hygiene
check_mcp_schema_ssot
report_sloc

echo "=== Norma Arch-Check Summary: $ERRORS error(s) ==="
[[ "$ERRORS" -eq 0 ]]
