#!/usr/bin/env bash
set -euo pipefail
umask 0077

ERRORS=0
fail() { echo "[ARCH-FAIL] $1"; ERRORS=$((ERRORS + 1)); }
pass() { echo "[ARCH-OK] $1"; }

prod_lines() {
  awk '
    BEGIN {
      sq = sprintf("%c", 39)
      state = 0; brace_depth = 0; paren_depth = 0; bracket_depth = 0
      in_str = 0; in_raw = 0; raw_hashes = 0; in_blk_comment = 0
    }
    {
      s = $0
      if (state == 0 && in_blk_comment == 0 && !in_str && !in_raw && s !~ /["#]|\/\*/) {
        printf "%d:%s\n", NR, s
        next
      }
      if (state == 2 && in_blk_comment == 0 && !in_str && !in_raw && s !~ /[{}"\/]/ && index(s, sq) == 0) {
        next
      }
      n = length(s)
      skip_line = (state != 0)
      i = 1
      while (i <= n) {
        c = substr(s, i, 1)
        c2 = (i < n) ? substr(s, i, 2) : ""

        if (in_blk_comment > 0) {
          if (c2 == "/*") { in_blk_comment++; i += 2 }
          else if (c2 == "*/") { in_blk_comment--; i += 2 }
          else { i++ }
          continue
        }
        if (in_str) {
          if (c == "\\") { i += 2 }
          else if (c == "\"") { in_str = 0; i++ }
          else { i++ }
          continue
        }
        if (in_raw) {
          if (c == "\"") {
            matched = (i + raw_hashes <= n) ? 1 : 0
            for (k = 1; matched && k <= raw_hashes; k++) {
              if (substr(s, i + k, 1) != "#") matched = 0
            }
            if (matched) { in_raw = 0; i += 1 + raw_hashes }
            else { i++ }
          } else { i++ }
          continue
        }

        if (c2 == "//") break
        if (c2 == "/*") { in_blk_comment = 1; i += 2; continue }

        if (c == "r" || c == "b" || c == "c") {
          prev = (i > 1) ? substr(s, i - 1, 1) : ""
          if (prev !~ /^[[:alnum:]_]$/) {
            j = i
            if ((c == "b" || c == "c") && i < n && substr(s, i + 1, 1) == "r") j = i + 1
            if (substr(s, j, 1) == "r") {
              k = j + 1
              while (k <= n && substr(s, k, 1) == "#") k++
              if (k <= n && substr(s, k, 1) == "\"") {
                in_raw = 1; raw_hashes = k - (j + 1); i = k + 1; continue
              }
            }
          }
        }

        if (c == "\"") { in_str = 1; i++; continue }

        if (c == sq) {
          if (i + 1 <= n && substr(s, i + 1, 1) == "\\") {
            k = i + 2
            if (k <= n) k++
            while (k <= n && substr(s, k, 1) != sq) k++
            if (k <= n) { i = k + 1; continue }
          } else if (i + 2 <= n && substr(s, i + 2, 1) == sq) {
            i += 3; continue
          }
          i++; continue
        }

        if (state == 0 && c == "#") {
          rest = substr(s, i)
          if (match(rest, /^#\[[[:space:]]*(cfg[[:space:]]*\([[:space:]]*test[[:space:]]*\)|test)[[:space:]]*\]/)) {
            state = 1; skip_line = 1
            paren_depth = 0; bracket_depth = 0; brace_depth = 0
            i += RLENGTH; continue
          }
        }

        if (state == 1) {
          if (c == "(") paren_depth++
          else if (c == ")" && paren_depth > 0) paren_depth--
          else if (c == "[") bracket_depth++
          else if (c == "]" && bracket_depth > 0) bracket_depth--
          else if (paren_depth == 0 && bracket_depth == 0) {
            if (c == ";") state = 0
            else if (c == "{") { state = 2; brace_depth = 1 }
          }
        } else if (state == 2) {
          if (c == "{") brace_depth++
          else if (c == "}") {
            brace_depth--
            if (brace_depth == 0) state = 0
          }
        }
        i++
      }
      if (!skip_line) printf "%d:%s\n", NR, s
    }
  ' "$1"
}

check_crate_boundaries() {
  if grep -rnE 'rusqlite|tokio|axum|std::fs|std::net' crates/norma-core/src/ \
      --exclude='*_test.rs' --exclude='*proptest*.rs' >/dev/null 2>&1; then
    fail "norma-core violates pure-Rust crate boundary"
  else
    pass "norma-core pure-Rust crate boundary"
  fi
  if grep -rnE 'rusqlite|libsqlite3|sqlite3|tokio|axum|std::net|extern[[:space:]]+"(C|system)"|libc::|#\[no_mangle\]' crates/norma-engine/src/ \
      --exclude='*_test.rs' --exclude='*proptest*.rs' >/dev/null 2>&1; then
    fail "norma-engine violates pure-Rust/zero-SQLite/zero-FFI crate boundary"
  else
    pass "norma-engine pure-Rust/zero-SQLite/zero-FFI crate boundary"
  fi
  if grep -rnE '(^|[^[:alnum:]_])(tokio|axum)(::|[^[:alnum:]_])' crates/norma-store/src/ \
      --exclude='*_test.rs' --exclude='tests*.rs' >/dev/null 2>&1; then
    fail "norma-store violates sync-NMG1 crate boundary"
  else
    pass "norma-store sync-NMG1 crate boundary"
  fi
  if grep -rniE 'rusqlite|libsqlite3' Cargo.toml crates/*/Cargo.toml crates/*/src/ >/dev/null 2>&1; then
    fail "forbidden rusqlite/libsqlite3 reference found in manifests or crates/*/src/"
  else
    pass "zero rusqlite/libsqlite3 references across manifests and crates/*/src/"
  fi
  if grep -qE 'norma-eval' crates/norma-cli/Cargo.toml; then
    fail "norma-cli must never depend on norma-eval"
  else
    pass "norma-cli isolated from norma-eval"
  fi
}

check_zero_embedding_manifest() {
  if grep -rnE '^\s*(ort|fastembed|candle|candle-core|tch|burn|tokenizers|hf-hub|onnxruntime)\b' Cargo.toml crates/*/Cargo.toml >/dev/null 2>&1; then
    fail "forbidden neural/embedding crate found in Cargo.toml"
  else
    pass "zero neural/embedding crates in manifests"
  fi
}

check_retired_leakage() {
  if grep -rni 'openviking' crates/ >/dev/null 2>&1; then
    fail "retired-system reference found in crates/"
  else
    pass "zero retired-system references"
  fi
}

check_field_format_ssot() {
  if grep -rnE 'FIELD_IMAGE_FORMAT_VERSION_V2|load_v2_fallback|read_compiled_space_base|write_compiled_space_base' crates/norma-store/src/ >/dev/null 2>&1; then
    fail "legacy v1/v2 field-image codec symbols present in norma-store"
  else
    pass "single V3/NSC2 field-image format SSOT"
  fi
}

check_zero_prod_dead_code() {
  local hits
  hits="$(find crates -path '*/src/*' -name '*.rs' \
    -not -name '*_test.rs' -not -name 'tests.rs' -not -name 'tests_*.rs' \
    -not -path '*/tests/*' | sort | while IFS= read -r f; do
      prod_lines "$f" | awk -v f="$f" '{
        idx = index($0, ":")
        ln = substr($0, 1, idx - 1)
        line = substr($0, idx + 1)
        if (line ~ /allow\([^)]*dead_code/) print f ":" ln ":" line
      }'
    done)"
  if [[ -n "$hits" ]]; then
    fail "production allow(dead_code) found: $hits"
  else
    pass "zero production allow(dead_code)"
  fi
}

check_unsafe_forbid() {
  if ! grep -qE 'unsafe_code\s*=\s*"forbid"' Cargo.toml; then
    fail "workspace Cargo.toml missing unsafe_code = \"forbid\""
  else
    pass "workspace unsafe_code = \"forbid\" enforced"
  fi

  local mf
  for mf in crates/*/Cargo.toml; do
    local crate_dir
    crate_dir="$(dirname "$mf")"
    local crate_name
    crate_name="$(basename "$crate_dir")"
    if [[ "$crate_name" == "norma-sys" ]]; then
      if ! grep -qE '^#!\[deny\(unsafe_op_in_unsafe_fn\)\]' "$crate_dir/src/lib.rs"; then
        fail "crates/norma-sys/src/lib.rs missing #![deny(unsafe_op_in_unsafe_fn)]"
      else
        pass "norma-sys enforces #![deny(unsafe_op_in_unsafe_fn)]"
      fi
      local sys_sloc
      sys_sloc="$(find "$crate_dir/src" -type f -name '*.rs' -not -name '*_test.rs' -not -name 'tests*.rs' | sort | while IFS= read -r f; do
        prod_lines "$f" | awk '{
          idx = index($0, ":")
          line = substr($0, idx + 1)
          if (line ~ /^[[:space:]]*$/ || line ~ /^[[:space:]]*\/\//) next
          print line
        }'
      done | wc -l)"
      if [[ "$sys_sloc" -gt 900 ]]; then
        fail "crates/norma-sys prod SLOC ($sys_sloc) exceeds 900 SLOC ceiling"
      else
        pass "crates/norma-sys prod SLOC ($sys_sloc <= 900)"
      fi
      if grep -rnE 'tokio|axum|std::net|TcpListener|UnixListener|UnixStream|NormaStore|NormaService|LedgerPayload|EventRecord|Redactor' "$crate_dir/src/" \
          --exclude='*_test.rs' --exclude='tests*.rs' >/dev/null 2>&1; then
        fail "crates/norma-sys contains forbidden business or network logic"
      else
        pass "crates/norma-sys free of business/network logic"
      fi
      continue
    fi

    local has_forbid=0
    if grep -qE 'unsafe_code[[:space:]]*=[[:space:]]*"forbid"' "$mf"; then
      has_forbid=1
    elif awk '/^\[lints\]/{f=1; next} /^\[/{f=0} f && /workspace[[:space:]]*=[[:space:]]*true/{ok=1} END{exit !ok}' "$mf"; then
      has_forbid=1
    fi
    if [[ "$has_forbid" -eq 0 ]]; then
      fail "$mf missing unsafe_code = \"forbid\" or [lints] workspace = true"
    fi
    if [[ "$crate_name" == "norma-ingest" ]]; then
      if ! grep -qE '^#!\[forbid\(unsafe_code\)\]' "$crate_dir/src/lib.rs"; then
        fail "crates/norma-ingest/src/lib.rs missing #![forbid(unsafe_code)]"
      fi
    fi
  done

  local stray_unsafe
  stray_unsafe="$(find crates -path '*/src/*' -name '*.rs' \
    -not -path 'crates/norma-sys/*' \
    -not -name '*_test.rs' -not -name 'tests.rs' -not -name 'tests_*.rs' \
    -not -path '*/tests/*' | sort | while IFS= read -r f; do
      prod_lines "$f" | awk -v f="$f" '{
        idx = index($0, ":")
        ln = substr($0, 1, idx - 1)
        line = substr($0, idx + 1)
        if (line ~ /(^|[^[:alnum:]_])unsafe[[:space:]]*(\{|fn[[:space:]]|impl[[:space:]])/) print f ":" ln ":" line
      }'
    done)"
  if [[ -n "$stray_unsafe" ]]; then
    fail "unsafe code found outside norma-sys: $stray_unsafe"
  else
    pass "zero unsafe code outside norma-sys"
  fi
}

check_schema_ssot() {
  local consts
  consts="$(awk '/pub const TOOL_MEM_[A-Z0-9_]+:/ { sub(/:.*/, "", $3); print $3 }' crates/norma-server/src/schemas.rs)"
  local missing=0
  while IFS= read -r c; do
    [[ -z "$c" ]] && continue
    if ! grep -qE "^[[:space:]]*${c},$" crates/norma-server/src/schemas.rs; then
      fail "schema constant $c missing from TOOL_SPECS/EXTRA_TOOL_SPECS"
      missing=1
    fi
  done <<< "$consts"
  if [[ "$missing" -eq 0 ]]; then
    pass "MCP tool schema SSOT parity"
  fi
}

check_zero_bloat_manifests() {
  local bad_deps=""
  local mf
  for mf in Cargo.toml crates/*/Cargo.toml; do
    local found
    found="$(awk -v mf="$mf" '
      function is_allowed(pkg) {
        if (mf ~ /crates\/norma-sys\/Cargo\.toml$/) {
          return 0
        }
        if (mf ~ /crates\/norma-ingest\/Cargo\.toml$/) {
          return (pkg == "norma-core")
        }
        return (pkg == "norma-sys" || pkg == "norma-lexicon" || pkg == "norma-core" || pkg == "norma-ingest" || pkg == "norma-engine" || pkg == "norma-store" || pkg == "norma-server" || pkg == "blake3" || pkg == "regex" || pkg == "arc-swap" || pkg == "fst" || pkg == "aho-corasick")
      }
      /^[[:space:]]*#/ { next }
      /^[[:space:]]*\[/ {
        hdr = $0
        sub(/[[:space:]]*#.*$/, "", hdr)
        in_deps = 0
        in_subtable = 0
        if (hdr ~ /^\[((workspace|target\.[^]]+)\.)?(dev-|build-)?dependencies\][[:space:]]*$/) {
          in_deps = 1
        } else if (hdr ~ /^\[((workspace|target\.[^]]+)\.)?(dev-|build-)?dependencies\.[^]]+\][[:space:]]*$/) {
          subtable_pkg = hdr
          sub(/^.*dependencies\./, "", subtable_pkg)
          sub(/\][[:space:]]*$/, "", subtable_pkg)
          sub(/\..*$/, "", subtable_pkg)
          gsub(/^["'\''[:space:]]+|["'\''[:space:]]+$/, "", subtable_pkg)
          if (!is_allowed(subtable_pkg)) {
            print FILENAME ":" NR ":" subtable_pkg
          }
          in_subtable = 1
        }
        next
      }
      in_deps && /^[[:space:]]*[a-zA-Z0-9_-]+[[:space:]]*(\.workspace)?[[:space:]]*=/ {
        line = $0
        sub(/^[[:space:]]*/, "", line)
        sub(/[[:space:].=].*$/, "", line)
        if (!is_allowed(line)) {
          print FILENAME ":" NR ":" line
        }
      }
      (in_deps || in_subtable) && /package[[:space:]]*=[[:space:]]*["'\''][^"'\'']+["'\'']/ {
        pkg_line = $0
        sub(/^.*package[[:space:]]*=[[:space:]]*["'\'']/, "", pkg_line)
        sub(/["'\''].*$/, "", pkg_line)
        if (!is_allowed(pkg_line)) {
          print FILENAME ":" NR ":" pkg_line
        }
      }
    ' "$mf")"
    if [[ -n "$found" ]]; then
      bad_deps="${bad_deps}${found} "
    fi
  done
  if [[ -n "$bad_deps" ]]; then
    fail "forbidden external dependency outside {blake3, regex, arc-swap, fst, aho-corasick} in manifests: $bad_deps"
  else
    pass "manifest dependency allowlist {blake3, regex, arc-swap, fst, aho-corasick} enforced"
  fi

  if grep -rnE '^\s*fst\s*=' Cargo.toml crates/*/Cargo.toml | grep -v 'default-features = false' | grep -v 'workspace = true' >/dev/null 2>&1; then
    fail "fst dependency must set default-features = false (no fst mmap feature)"
  elif grep -rnE '^\s*fst\s*=.*mmap' Cargo.toml crates/*/Cargo.toml >/dev/null 2>&1; then
    fail "fst mmap feature is forbidden; use norma-sys::SealedMmapRo"
  else
    pass "fst default-features = false (zero fst mmap) enforced"
  fi

  if grep -rnE '^\s*aho-corasick\s*=' Cargo.toml crates/*/Cargo.toml | grep -v 'workspace = true' | grep -v 'perf-literal' >/dev/null 2>&1; then
    fail "aho-corasick must explicitly declare [\"std\", \"perf-literal\"]"
  else
    pass "aho-corasick [\"std\", \"perf-literal\"] enforced"
  fi

  local bad_src
  bad_src="$(find crates -path '*/src/*' -name '*.rs' \
    -not -name '*_test.rs' -not -name 'tests.rs' -not -name 'tests_*.rs' \
    -not -path '*/tests/*' | sort | while IFS= read -r f; do
      prod_lines "$f" | awk -v f="$f" '{
        idx = index($0, ":")
        ln = substr($0, 1, idx - 1)
        line = substr($0, idx + 1)
        if (line ~ /(^|[^[:alnum:]_])use[[:space:]]+(tokio|axum|tower_http|serde|serde_json|clap|tracing|tracing_subscriber|ulid|tempfile|rustc_hash|thiserror|reqwest|hyper|rusqlite|libsqlite3)([^[:alnum:]_]|$)|(^|[^[:alnum:]_:])(tokio|axum|tower_http|serde|serde_json|clap|tracing|tracing_subscriber|ulid|tempfile|rustc_hash|thiserror|reqwest|hyper|rusqlite|libsqlite3)::/) {
          print f ":" ln ":" line
        }
      }'
    done)"
  if [[ -n "$bad_src" ]]; then
    fail "stripped dependency symbol found in crates/*/src/: $bad_src"
  else
    pass "zero stripped dependency symbols in crates/*/src/"
  fi
}

check_crate_boundaries
check_zero_embedding_manifest
check_zero_bloat_manifests
check_retired_leakage
check_field_format_ssot
check_zero_prod_dead_code
check_unsafe_forbid
check_schema_ssot

echo "=== Norma Arch-Check Summary: $ERRORS error(s) ==="
[[ "$ERRORS" -eq 0 ]]
