#!/usr/bin/env bash
# ==============================================================================
# Norma Self-Contained Rust L1 Security Ratchet (scripts/check-rust-l1.sh)
#
# Zero external dependencies (POSIX bash + awk + grep + find + sort).
# Uses SIGPIPE-safe here-strings (<<<) across all production Rust files
# (excluding #[cfg(test)] items, #[test] functions, target/, tests/, benches/,
# examples/, *_test.rs, *_proptest.rs, tests.rs, tests_*.rs, and build.rs):
#   [1] Unsafe boundary: unsafe block / unsafe impl Send|Sync without // SAFETY: (FAIL)
#   [2] FFI boundary: extern "C"/"system" fn without catch_unwind or // SAFETY-FFI: (WARN)
#   [3] Panic hygiene: production .unwrap() (FAIL) & .expect() (WARN); escape // INVARIANT:
#   [4] Panic-DoS: direct range slicing without .get(..) (WARN); escape // SLICE-SAFE:
#   [5] Zeroize & DSE traps: ptr::write_bytes without compiler_fence (FAIL);
#       mem::forget/ManuallyDrop::new/Box::leak in secret-bearing files (FAIL);
#       Copy/Debug/Serialize derive in secret-bearing files (WARN)
#   [6] Async hazard: std::sync::{Mutex,RwLock}, std::thread::sleep, std::fs:: in
#       async files without spawn_blocking or // ASYNC-SYNC-OK: (FAIL)
#
# Usage: bash scripts/check-rust-l1.sh [target_dir]
# ==============================================================================
set -euo pipefail
umask 0077

if [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]]; then
  echo "Usage: $0 [target_dir | --self-test]"
  echo "Runs self-contained Rust L1 static security checks. Exits non-zero on any FAIL."
  exit 0
fi

if [[ "${1:-}" == "--self-test" ]]; then
  TMP_DIR="$(mktemp -d)"
  trap 'rm -rf -- "$TMP_DIR"' EXIT

  mkdir -p "$TMP_DIR/clean/crates/norma-sys/src"
  cat >"$TMP_DIR/clean/crates/norma-sys/src/lib.rs" <<'EOF'
pub fn ok() -> usize {
    // SAFETY: Trivial non-dereferencing block for self-test.
    unsafe { 1 + 1 }
}
EOF
  if ! bash "$0" "$TMP_DIR/clean/crates" >/dev/null 2>&1; then
    echo "[SELF-TEST FAIL] clean fixture should pass" >&2
    exit 1
  fi

  mkdir -p "$TMP_DIR/bad-unwrap/crates/norma-store/src"
  cat >"$TMP_DIR/bad-unwrap/crates/norma-store/src/lib.rs" <<'EOF'
pub fn bad_unwrap(v: Option<u32>) -> u32 {
    v.unwrap()
}
EOF
  if bash "$0" "$TMP_DIR/bad-unwrap/crates" >/dev/null 2>&1; then
    echo "[SELF-TEST FAIL] production .unwrap() in non-core crate was not rejected" >&2
    exit 1
  fi

  mkdir -p "$TMP_DIR/bad-unsafe/crates/norma-sys/src"
  cat >"$TMP_DIR/bad-unsafe/crates/norma-sys/src/lib.rs" <<'EOF'
pub fn bad_unsafe() -> usize {
    unsafe { 1 + 1 }
}
EOF
  if bash "$0" "$TMP_DIR/bad-unsafe/crates" >/dev/null 2>&1; then
    echo "[SELF-TEST FAIL] unsafe block without // SAFETY: was not rejected" >&2
    exit 1
  fi

  mkdir -p "$TMP_DIR/bad-derive-secret/crates/norma-cli/src"
  cat >"$TMP_DIR/bad-derive-secret/crates/norma-cli/src/lib.rs" <<'EOF'
#[derive(Debug)]
pub struct ServeConfig {
    pub auth_token: Option<String>,
}
EOF
  DERIVE_OUT="$(bash "$0" "$TMP_DIR/bad-derive-secret/crates" 2>&1)"
  if ! grep -qE '^\[WARN\].*Copy/Debug/Serialize derive' <<<"$DERIVE_OUT"; then
    echo "[SELF-TEST FAIL] single-trait #[derive(Debug)] on auth_token struct did not trigger warning" >&2
    exit 1
  fi

  mkdir -p "$TMP_DIR/bad-cfg-test-header/crates/norma-store/src"
  cat >"$TMP_DIR/bad-cfg-test-header/crates/norma-store/src/lib.rs" <<'EOF'
#[cfg(test)]
use std::fmt;

pub fn bad_after_cfg_test(v: Option<u32>) -> u32 {
    v.unwrap()
}
EOF
  if bash "$0" "$TMP_DIR/bad-cfg-test-header/crates" >/dev/null 2>&1; then
    echo "[SELF-TEST FAIL] production .unwrap() after top-level #[cfg(test)] use was not rejected" >&2
    exit 1
  fi

  echo "[SELF-TEST OK] check-rust-l1.sh rejected production .unwrap(), undocumented unsafe, single-trait #[derive(Debug)] on auth_token, and post-#[cfg(test)] .unwrap()"
  exit 0
fi

TARGET_DIR="${1:-.}"
if [[ ! -d "$TARGET_DIR" ]]; then
  echo "[FAIL] target directory not found: $TARGET_DIR" >&2
  exit 2
fi

ERRORS=0
WARNINGS=0

fail() { echo "[FAIL] $1"; ERRORS=$((ERRORS + 1)); }
warn() { echo "[WARN] $1"; WARNINGS=$((WARNINGS + 1)); }

RS_FILES=()
while IFS= read -r f; do
  RS_FILES+=("$f")
done < <(find "$TARGET_DIR" -type f -name '*.rs' \
  -not -path '*/target/*' -not -path '*/.git/*' \
  -not -path '*/tests/*' -not -path '*/benches/*' -not -path '*/examples/*' \
  -not -name '*_test.rs' -not -name '*_proptest.rs' -not -name 'tests.rs' -not -name 'tests_*.rs' \
  -not -name 'build.rs' | sort)

if [[ "${#RS_FILES[@]}" -eq 0 ]]; then
  echo "[OK] No production .rs files under $TARGET_DIR"
  echo "=== Rust L1 Security Gate Summary: 0 error(s), 0 warning(s) ==="
  exit 0
fi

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

for file in "${RS_FILES[@]}"; do
  PROD="$(prod_lines "$file")"
  [[ -z "$PROD" ]] && continue

  # 1. Unsafe boundary: unsafe block or unsafe impl Send/Sync without preceding // SAFETY:
  while IFS= read -r hit; do
    [[ -n "$hit" ]] && fail "$file:$hit — unsafe without preceding '// SAFETY:' comment"
  done < <(awk '
    {
      idx = index($0, ":")
      ln = substr($0, 1, idx - 1) + 0
      text = substr($0, idx + 1)
      lines[ln] = text
      if (text ~ /(^|[^[:alnum:]_])unsafe[[:space:]]*(\{|impl[[:space:]]+(Send|Sync))/) {
        if (text !~ /\/\/[[:space:]]*SAFETY:/ &&
            lines[ln-1] !~ /\/\/[[:space:]]*SAFETY:/ &&
            lines[ln-2] !~ /\/\/[[:space:]]*SAFETY:/) {
          print ln ":" text
        }
      }
    }
  ' <<<"$PROD")

  # 2. FFI boundary: extern "C"/"system" fn without catch_unwind (or // SAFETY-FFI:)
  if grep -qE 'extern[[:space:]]+"(C|system)"[[:space:]]+fn[[:space:]]' <<<"$PROD"; then
    if ! grep -qE 'catch_unwind|SAFETY-FFI:' <<<"$PROD"; then
      warn "$file — extern \"C\" fn without catch_unwind (panic across FFI is UB; annotate // SAFETY-FFI: if infallible)"
    fi
  fi

  # 3. Production .unwrap() (FAIL) & .expect() (WARN); escape hatch: // INVARIANT:
  while IFS= read -r hit; do
    [[ -n "$hit" ]] && fail "$file:$hit — production .unwrap() forbidden (use ? or Result)"
  done < <(grep -E '\.unwrap\([[:space:]]*\)' <<<"$PROD" | grep -vE 'INVARIANT:|#[[:space:]]*expect\(' || true)

  while IFS= read -r hit; do
    [[ -n "$hit" ]] && warn "$file:$hit — production .expect() review (prefer ? or annotate // INVARIANT:)"
  done < <(grep -E '\.expect\(' <<<"$PROD" | grep -vE 'INVARIANT:|#[[:space:]]*expect\(' || true)

  # 4. Panic-DoS: direct range slicing (e.g. s[..n], buf[a..b]) without .get(..)
  while IFS= read -r hit; do
    [[ -n "$hit" ]] && warn "$file:$hit — direct range slicing (panic-DoS / UTF-8 boundary hazard; prefer .get(..))"
  done < <(grep -E '[[:alnum:]_\)]\[[^]]*\.\.[^]]*\]' <<<"$PROD" | grep -vE '^[0-9]+:[[:space:]]*//|&\[|SLICE-SAFE:' || true)

  # 5. Zeroize & compiler DSE traps
  while IFS= read -r hit; do
    [[ -n "$hit" ]] && fail "$file:$hit — ptr::write_bytes is non-volatile & DSE-eliminable (use zeroize crate)"
  done < <(grep -E 'ptr::write_bytes[[:space:]]*\(' <<<"$PROD" | grep -vE 'compiler_fence' || true)

  if grep -qiE '(secret|private_?key|signing_?key|master_?key|session_?key|password|passphrase|auth_?token|api_?key|seed|nonce|credential)' <<<"$PROD"; then
    while IFS= read -r hit; do
      [[ -n "$hit" ]] && fail "$file:$hit — mem::forget/ManuallyDrop/Box::leak in secret-bearing file bypasses ZeroizeOnDrop"
    done < <(grep -E '(^|[^[:alnum:]_])(mem::forget|ManuallyDrop::new|Box::leak)[[:space:]]*\(' <<<"$PROD" || true)

    while IFS= read -r hit; do
      [[ -n "$hit" ]] && warn "$file:$hit — Copy/Debug/Serialize derive in secret-bearing file (verify no secret type leaks or skips Drop)"
    done < <(grep -E '#\[derive[[:space:]]*\(([^)]*[^)[:alnum:]_])?(Copy|Debug|Serialize)([^[:alnum:]_]|$)' <<<"$PROD" || true)
  fi

  # 6. Async hazard: std::sync::{Mutex,RwLock} or blocking std I/O in async file
  if grep -qE '(^|[^[:alnum:]_])async[[:space:]]+(fn|move|\{)|\.await([^[:alnum:]_]|$)' <<<"$PROD"; then
    while IFS= read -r hit; do
      [[ -n "$hit" ]] && fail "$file:$hit — std::sync::Mutex/RwLock or blocking std call in async file (use tokio::sync / spawn_blocking or annotate // ASYNC-SYNC-OK:)"
    done < <(grep -E 'std::sync::(Mutex|RwLock)|std::thread::sleep|std::fs::' <<<"$PROD" | grep -vE 'spawn_blocking|ASYNC-SYNC-OK:' || true)
  fi
done

echo "=== Rust L1 Security Gate Summary: $ERRORS error(s), $WARNINGS warning(s) ==="
[[ "$ERRORS" -eq 0 ]]
