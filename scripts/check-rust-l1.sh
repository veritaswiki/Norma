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

  mkdir -p "$TMP_DIR/rule5-field-precision/crates/norma-server/src"
  cat >"$TMP_DIR/rule5-field-precision/crates/norma-server/src/lib.rs" <<'EOF'
// Positive 1: multi-line derive + generic + #[cfg(...)] + api_key field
#[derive(
    Clone,
    Debug,
)]
#[cfg(unix)]
pub struct GenericClientConfig<T>
where
    T: Clone,
{
    pub endpoint: T,
    #[cfg(unix)]
    pub api_key: Option<String>,
}

// Positive 2: nested sensitive type in field
pub struct AuthToken(String);

#[derive(Debug)]
pub struct WrapperConfig {
    pub inner: AuthToken,
}

// Positive 3: renamed field via serde attribute
#[derive(Serialize)]
pub struct RenamedSecretPayload {
    #[serde(rename = "auth_token")]
    pub value: String,
}

// Positive 4: tuple newtype with sensitive name
#[derive(Debug)]
pub struct SessionKey(pub [u8; 32]);

// Positive 5: enum struct variant with sensitive field
#[derive(Debug)]
pub enum AuthMode {
    None,
    Bearer {
        bearer: String,
    },
}

// Positive 6: pub(crate) visibility modifier with parens before struct
#[derive(Debug)]
pub(crate) struct InternalCreds {
    pub password: String,
}

// Positive 7: enum tuple variant with sensitive variant name
#[derive(Debug)]
pub enum Cred {
    None,
    ApiKey(String),
}

// Positive 8: multi-line enum tuple variant with sensitive payload type
#[derive(Debug)]
pub enum MultiLineEnum {
    Token(
        AuthToken,
    ),
}

// Positive 9: generic struct with Fn(...) -> ... bound containing parens and arrow
#[derive(Debug)]
pub struct GenericFnSecret<F: Fn(u8) -> u8> {
    pub callback: F,
    pub secret_val: String,
}

// Negative 1: unrelated struct in same file where external_semantic_seeds appears elsewhere
pub fn helper_using_seeds() {
    let external_semantic_seeds = vec!["alpha", "beta"];
    let _ = external_semantic_seeds.len();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnrelatedQueryMeta {
    pub limit: usize,
    pub space_id: String,
}

// Negative 2: manual Debug impl (no Copy/Debug/Serialize derive) on secret struct
#[derive(Clone)]
pub struct RedactedConfig {
    pub auth_token: Option<String>,
}
EOF
  RULE5_OUT="$(bash "$0" "$TMP_DIR/rule5-field-precision/crates" 2>&1)"
  RULE5_WARNS="$(grep -cE '^\[WARN\].*Copy/Debug/Serialize derive' <<<"$RULE5_OUT" || true)"
  if [[ "$RULE5_WARNS" -ne 9 ]]; then
    echo "[SELF-TEST FAIL] rule5-field-precision expected 9 warnings, got $RULE5_WARNS" >&2
    echo "$RULE5_OUT" >&2
    exit 1
  fi
  if grep -qE 'UnrelatedQueryMeta|RedactedConfig' <<<"$RULE5_OUT"; then
    echo "[SELF-TEST FAIL] rule5-field-precision falsely warned on unrelated or non-Debug struct" >&2
    echo "$RULE5_OUT" >&2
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

  echo "[SELF-TEST OK] check-rust-l1.sh rejected production .unwrap(), undocumented unsafe, post-#[cfg(test)] .unwrap(), and verified field-level Rule 5 precision (9 positive, 2 negative)"
  exit 0
fi

TARGET_DIR="${1:-.}"
if [[ ! -d "$TARGET_DIR" ]]; then
  echo "[FAIL] target directory not found: $TARGET_DIR" >&2
  exit 2
fi

ERRORS=0
WARNINGS=0

ERR_UNSAFE=0
WARN_FFI=0
ERR_PANIC=0
WARN_PANIC=0
WARN_SLICE=0
ERR_SECRET=0
WARN_SECRET=0
ERR_ASYNC=0

ANN_SAFETY=0
ANN_SAFETY_FFI=0
ANN_INVARIANT=0
ANN_SLICE_SAFE=0
ANN_ASYNC_OK=0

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

  # Count accepted manual annotations in production lines
  ANN_SAFETY=$((ANN_SAFETY + $(grep -cE '//[[:space:]]*SAFETY:' <<<"$PROD" || true)))
  ANN_SAFETY_FFI=$((ANN_SAFETY_FFI + $(grep -cE '//[[:space:]]*SAFETY-FFI:' <<<"$PROD" || true)))
  ANN_INVARIANT=$((ANN_INVARIANT + $(grep -cE 'INVARIANT:' <<<"$PROD" || true)))
  ANN_SLICE_SAFE=$((ANN_SLICE_SAFE + $(grep -cE 'SLICE-SAFE:' <<<"$PROD" || true)))
  ANN_ASYNC_OK=$((ANN_ASYNC_OK + $(grep -cE 'ASYNC-SYNC-OK:' <<<"$PROD" || true)))

  # 1. Unsafe boundary: unsafe block or unsafe impl Send/Sync without preceding // SAFETY:
  while IFS= read -r hit; do
    if [[ -n "$hit" ]]; then
      fail "$file:$hit — unsafe without preceding '// SAFETY:' comment"
      ERR_UNSAFE=$((ERR_UNSAFE + 1))
    fi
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
      WARN_FFI=$((WARN_FFI + 1))
    fi
  fi

  # 3. Production .unwrap() (FAIL) & .expect() (WARN); escape hatch: // INVARIANT:
  while IFS= read -r hit; do
    if [[ -n "$hit" ]]; then
      fail "$file:$hit — production .unwrap() forbidden (use ? or Result)"
      ERR_PANIC=$((ERR_PANIC + 1))
    fi
  done < <(grep -E '\.unwrap\([[:space:]]*\)' <<<"$PROD" | grep -vE 'INVARIANT:|#[[:space:]]*expect\(' || true)

  while IFS= read -r hit; do
    if [[ -n "$hit" ]]; then
      warn "$file:$hit — production .expect() review (prefer ? or annotate // INVARIANT:)"
      WARN_PANIC=$((WARN_PANIC + 1))
    fi
  done < <(grep -E '\.expect\(' <<<"$PROD" | grep -vE 'INVARIANT:|#[[:space:]]*expect\(' || true)

  # 4. Panic-DoS: direct range slicing (e.g. s[..n], buf[a..b]) without .get(..)
  while IFS= read -r hit; do
    if [[ -n "$hit" ]]; then
      warn "$file:$hit — direct range slicing (panic-DoS / UTF-8 boundary hazard; prefer .get(..))"
      WARN_SLICE=$((WARN_SLICE + 1))
    fi
  done < <(grep -E '[[:alnum:]_\)]\[[^]]*\.\.[^]]*\]' <<<"$PROD" | grep -vE '^[0-9]+:[[:space:]]*//|&\[|SLICE-SAFE:' || true)

  # 5. Zeroize & compiler DSE traps + struct/enum field-level sensitive derive check
  while IFS= read -r hit; do
    if [[ -n "$hit" ]]; then
      fail "$file:$hit — ptr::write_bytes is non-volatile & DSE-eliminable (use zeroize crate)"
      ERR_SECRET=$((ERR_SECRET + 1))
    fi
  done < <(grep -E 'ptr::write_bytes[[:space:]]*\(' <<<"$PROD" | grep -vE 'compiler_fence' || true)

  if grep -qiE '(secret|private_?key|signing_?key|master_?key|session_?key|password|passphrase|auth_?token|api_?key|bearer|cookie|seed|nonce|credential)' <<<"$PROD"; then
    while IFS= read -r hit; do
      if [[ -n "$hit" ]]; then
        fail "$file:$hit — mem::forget/ManuallyDrop/Box::leak in secret-bearing file bypasses ZeroizeOnDrop"
        ERR_SECRET=$((ERR_SECRET + 1))
      fi
    done < <(grep -E '(^|[^[:alnum:]_])(mem::forget|ManuallyDrop::new|Box::leak)[[:space:]]*\(' <<<"$PROD" || true)
  fi

  # Field-level sensitive derive check: inspect the struct/enum body immediately following
  # #[derive(...Copy|Debug|Serialize...)] for sensitive field names, nested types, tuple
  # payloads, or #[serde(rename = "...")] attributes.
  while IFS= read -r hit; do
    if [[ -n "$hit" ]]; then
      warn "$file:$hit — Copy/Debug/Serialize derive on sensitive-field type (redact Debug or remove Serialize/Copy)"
      WARN_SECRET=$((WARN_SECRET + 1))
    fi
  done < <(awk '
    BEGIN {
      sens = "(secret|private_?key|signing_?key|master_?key|session_?key|password|passphrase|auth_?token|api_?key|bearer|cookie|seed|nonce|credential)"
      st = 0
      has_sens_derive = 0
      derive_ln = 0
      derive_text = ""
      derive_buf = ""
      attr_depth = 0
      item_kind = ""
      item_name = ""
      seen_where = 0
      angle_depth = 0
      brace_depth = 0
      paren_depth = 0
      enum_paren_depth = 0
      hit = 0
    }
    function strip_comment(s,    i, n, c, c2, in_s) {
      n = length(s)
      in_s = 0
      for (i = 1; i <= n; i++) {
        c = substr(s, i, 1)
        if (in_s) {
          if (c == "\\") { i++; continue }
          if (c == "\"") in_s = 0
          continue
        }
        if (c == "\"") { in_s = 1; continue }
        c2 = (i < n) ? substr(s, i, 2) : ""
        if (c2 == "//") return substr(s, 1, i - 1)
      }
      return s
    }
    function count_char(s, ch,    i, n, cnt) {
      cnt = 0; n = length(s)
      for (i = 1; i <= n; i++) if (substr(s, i, 1) == ch) cnt++
      return cnt
    }
    function reset_state() {
      st = 0
      has_sens_derive = 0
      derive_ln = 0
      derive_text = ""
      derive_buf = ""
      attr_depth = 0
      item_kind = ""
      item_name = ""
      seen_where = 0
      angle_depth = 0
      brace_depth = 0
      paren_depth = 0
      enum_paren_depth = 0
      hit = 0
    }
    function check_serde_rename(code,    low) {
      low = tolower(code)
      if (low ~ /rename[[:space:]]*=[[:space:]]*"[^"]*"/) {
        if (low ~ sens) hit = 1
      }
    }
    function check_enum_line(code, depth_before, paren_before,    vname, p1, p2, b1, b2, inner) {
      if (code ~ /^[[:space:]]*#\[/) {
        check_serde_rename(code)
        return
      }
      if (depth_before >= 2 || paren_before >= 1) {
        if (tolower(code) ~ sens) hit = 1
        return
      }
      # depth_before == 1 && paren_before == 0: inspect inline struct variant { ... } or tuple variant Name( ... )
      b1 = index(code, "{")
      if (b1 > 0) {
        inner = substr(code, b1 + 1)
        b2 = index(inner, "}")
        if (b2 > 0) inner = substr(inner, 1, b2 - 1)
        if (tolower(inner) ~ sens) hit = 1
      }
      p1 = index(code, "(")
      if (p1 > 0) {
        vname = substr(code, 1, p1 - 1)
        if (tolower(vname) ~ sens) hit = 1
        inner = substr(code, p1 + 1)
        p2 = index(inner, ")")
        if (p2 > 0) inner = substr(inner, 1, p2 - 1)
        if (tolower(inner) ~ sens) hit = 1
      }
    }
    {
      idx = index($0, ":")
      ln = substr($0, 1, idx - 1) + 0
      raw = substr($0, idx + 1)
      code = strip_comment(raw)
      trim = code
      gsub(/^[[:space:]]+|[[:space:]]+$/, "", trim)

      # State 0 or 1: detect #[derive(...)]
      if ((st == 0 || st == 1) && attr_depth == 0 && trim ~ /^#\[[[:space:]]*derive[[:space:]]*\(/) {
        if (st == 0) {
          derive_ln = ln
          derive_text = raw
        }
        derive_buf = trim
        if (index(derive_buf, ")") > 0) {
          if (derive_buf ~ /#\[[[:space:]]*derive[[:space:]]*\(([^)]*[^)[:alnum:]_])?(Copy|Debug|Serialize)([^[:alnum:]_]|$)/) {
            has_sens_derive = 1
            derive_ln = ln
            derive_text = raw
          }
          st = has_sens_derive ? 1 : 0
        } else {
          st = 10 # collecting multi-line #[derive(...)]
        }
        next
      }

      # State 10: continuing multi-line #[derive(...)]
      if (st == 10) {
        derive_buf = derive_buf " " trim
        if (index(trim, ")") > 0) {
          if (derive_buf ~ /#\[[[:space:]]*derive[[:space:]]*\(([^)]*[^)[:alnum:]_])?(Copy|Debug|Serialize)([^[:alnum:]_]|$)/) {
            has_sens_derive = 1
          }
          st = has_sens_derive ? 1 : 0
        }
        next
      }

      if (st == 0) next

      # State 1: awaiting struct/enum after sensitive #[derive(...)]
      if (st == 1) {
        if (trim == "") next
        if (attr_depth > 0) {
          attr_depth += count_char(trim, "[") - count_char(trim, "]")
          if (attr_depth < 0) attr_depth = 0
          next
        }
        if (trim ~ /^#\[/) {
          attr_depth = count_char(trim, "[") - count_char(trim, "]")
          if (attr_depth < 0) attr_depth = 0
          next
        }
        if (match(code, /(^|[^[:alnum:]_])(struct|enum)[[:space:]]+[[:alnum:]_]+/)) {
          rest = substr(code, RSTART, RLENGTH)
          sub(/^[^[:alnum:]_]+/, "", rest)
          split(rest, toks, /[[:space:]]+/)
          item_kind = toks[1]
          item_name = toks[2]
          seen_where = 0
          angle_depth = 0
          enum_paren_depth = 0
          hit = 0
          scan = substr(code, RSTART + RLENGTH)
          # Fall through to header scanning (st = 2) on the remainder after struct/enum <Name>
          st = 2
        } else {
          reset_state()
          next
        }
      } else if (st == 2) {
        scan = code
      }

      # State 2: scanning struct/enum header (generics / where) until {, (, or ; at angle_depth == 0
      if (st == 2) {
        bpos = 0; ppos = 0; spos = 0
        sn = length(scan)
        for (si = 1; si <= sn; si++) {
          sc = substr(scan, si, 1)
          sc2 = (si < sn) ? substr(scan, si, 2) : ""
          if (sc2 == "->") { si++; continue }
          if (sc == "<") { angle_depth++; continue }
          if (sc == ">" && angle_depth > 0) { angle_depth--; continue }
          if (angle_depth > 0) continue
          if (substr(scan, si) ~ /^where([^[:alnum:]_]|$)/ && (si == 1 || substr(scan, si - 1, 1) !~ /[[:alnum:]_]/)) {
            seen_where = 1
          }
          if (sc == "{") { bpos = si; break }
          if (sc == "(" && !seen_where && item_kind == "struct") { ppos = si; break }
          if (sc == ";") { spos = si; break }
        }
        if (bpos > 0) {
          # Braced body starts on this line
          after_b = substr(scan, bpos + 1)
          brace_depth = 1 + count_char(after_b, "{") - count_char(after_b, "}")
          if (item_kind == "struct") {
            if (tolower(after_b) ~ sens) hit = 1
          } else {
            check_enum_line(after_b, 1, 0)
            enum_paren_depth = count_char(after_b, "(") - count_char(after_b, ")")
            if (enum_paren_depth < 0) enum_paren_depth = 0
          }
          if (brace_depth <= 0) {
            if (hit) print derive_ln ":" derive_text
            reset_state()
          } else {
            st = 3
          }
          next
        }
        if (ppos > 0) {
          # Tuple struct starts on this line
          if (tolower(item_name) ~ sens) hit = 1
          after_p = substr(scan, ppos + 1)
          paren_depth = 1 + count_char(after_p, "(") - count_char(after_p, ")")
          if (tolower(after_p) ~ sens) hit = 1
          if (paren_depth <= 0) {
            if (hit) print derive_ln ":" derive_text
            reset_state()
          } else {
            st = 4
          }
          next
        }
        if (spos > 0) {
          # Unit struct
          reset_state()
          next
        }
        next
      }

      # State 3: inside braced struct or enum body
      if (st == 3) {
        depth_before = brace_depth
        paren_before = enum_paren_depth
        if (item_kind == "struct") {
          if (trim ~ /^#\[/) {
            check_serde_rename(code)
          } else if (trim != "" && trim != "}") {
            if (tolower(code) ~ sens) hit = 1
          }
        } else {
          check_enum_line(code, depth_before, paren_before)
          if (trim !~ /^#\[/) {
            enum_paren_depth += count_char(code, "(") - count_char(code, ")")
            if (enum_paren_depth < 0) enum_paren_depth = 0
          }
        }
        brace_depth += count_char(code, "{") - count_char(code, "}")
        if (brace_depth <= 0) {
          if (hit) print derive_ln ":" derive_text
          reset_state()
        }
        next
      }

      # State 4: inside multi-line tuple struct body
      if (st == 4) {
        if (trim ~ /^#\[/) {
          check_serde_rename(code)
        } else if (tolower(code) ~ sens) {
          hit = 1
        }
        paren_depth += count_char(code, "(") - count_char(code, ")")
        if (paren_depth <= 0) {
          if (hit) print derive_ln ":" derive_text
          reset_state()
        }
        next
      }
    }
  ' <<<"$PROD")

  # 6. Async hazard: std::sync::{Mutex,RwLock} or blocking std I/O in async file
  if grep -qE '(^|[^[:alnum:]_])async[[:space:]]+(fn|move|\{)|\.await([^[:alnum:]_]|$)' <<<"$PROD"; then
    while IFS= read -r hit; do
      if [[ -n "$hit" ]]; then
        fail "$file:$hit — std::sync::Mutex/RwLock or blocking std call in async file (use tokio::sync / spawn_blocking or annotate // ASYNC-SYNC-OK:)"
        ERR_ASYNC=$((ERR_ASYNC + 1))
      fi
    done < <(grep -E 'std::sync::(Mutex|RwLock)|std::thread::sleep|std::fs::' <<<"$PROD" | grep -vE 'spawn_blocking|ASYNC-SYNC-OK:' || true)
  fi
done

echo "--- Rule Breakdown (errors / warnings) ---"
echo "  [1] unsafe-boundary : $ERR_UNSAFE error(s), 0 warning(s)"
echo "  [2] ffi-boundary    : 0 error(s), $WARN_FFI warning(s)"
echo "  [3] panic-hygiene   : $ERR_PANIC error(s), $WARN_PANIC warning(s)"
echo "  [4] slice-bounds    : 0 error(s), $WARN_SLICE warning(s)"
echo "  [5] secret-hygiene  : $ERR_SECRET error(s), $WARN_SECRET warning(s)"
echo "  [6] async-hazard    : $ERR_ASYNC error(s), 0 warning(s)"
echo "--- Accepted Manual Annotations ---"
echo "  // SAFETY: $ANN_SAFETY, // SAFETY-FFI: $ANN_SAFETY_FFI, // INVARIANT: $ANN_INVARIANT, // SLICE-SAFE: $ANN_SLICE_SAFE, // ASYNC-SYNC-OK: $ANN_ASYNC_OK"
echo "=== Rust L1 Security Gate Summary: $ERRORS error(s), $WARNINGS warning(s) ==="
[[ "$ERRORS" -eq 0 ]]
