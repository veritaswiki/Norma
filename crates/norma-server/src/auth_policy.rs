use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use norma_core::{FromJson, JsonError, JsonValue, ToJson, constant_time_eq};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SpacePermission {
    Read,
    Write,
    Transition,
    Admin,
}

impl SpacePermission {
    #[must_use]
    pub fn all() -> BTreeSet<Self> {
        BTreeSet::from([Self::Read, Self::Write, Self::Transition, Self::Admin])
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Transition => "transition",
            Self::Admin => "admin",
        }
    }

    #[must_use]
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            "transition" => Some(Self::Transition),
            "admin" => Some(Self::Admin),
            _ => None,
        }
    }
}

impl ToJson for SpacePermission {
    fn to_json(&self) -> JsonValue {
        JsonValue::String(self.as_str().to_owned())
    }
}

impl FromJson for SpacePermission {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let s = v
            .as_str()
            .ok_or_else(|| JsonError::new("expected string for SpacePermission"))?;
        Self::from_str_opt(s)
            .ok_or_else(|| JsonError::new(format!("unknown SpacePermission '{s}'")))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ScopedKeyRecord {
    pub key_id: String,
    pub token_blake3_hex: String,
    pub allowed_spaces: BTreeSet<String>,
    pub permissions: BTreeSet<SpacePermission>,
    pub strict_ingress_reject: bool,
    pub expires_at_ms: Option<i64>,
    pub revoked: bool,
}

impl ToJson for ScopedKeyRecord {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("key_id".into(), self.key_id.to_json());
        m.insert("token_blake3_hex".into(), self.token_blake3_hex.to_json());
        m.insert(
            "allowed_spaces".into(),
            JsonValue::Array(self.allowed_spaces.iter().map(ToJson::to_json).collect()),
        );
        m.insert(
            "permissions".into(),
            JsonValue::Array(self.permissions.iter().map(ToJson::to_json).collect()),
        );
        m.insert(
            "strict_ingress_reject".into(),
            self.strict_ingress_reject.to_json(),
        );
        if let Some(exp) = self.expires_at_ms {
            m.insert("expires_at_ms".into(), exp.to_json());
        }
        m.insert("revoked".into(), self.revoked.to_json());
        JsonValue::Object(m)
    }
}

impl FromJson for ScopedKeyRecord {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let obj = v
            .as_object()
            .ok_or_else(|| JsonError::new("expected object for ScopedKeyRecord"))?;
        let key_id = obj
            .get("key_id")
            .ok_or_else(|| JsonError::new("missing ScopedKeyRecord.key_id"))?;
        let tok = obj
            .get("token_blake3_hex")
            .ok_or_else(|| JsonError::new("missing ScopedKeyRecord.token_blake3_hex"))?;
        let allowed_spaces = match obj.get("allowed_spaces") {
            None | Some(JsonValue::Null) => BTreeSet::new(),
            Some(val) => Vec::<String>::from_json(val)?.into_iter().collect(),
        };
        let permissions = match obj.get("permissions") {
            None | Some(JsonValue::Null) => BTreeSet::new(),
            Some(val) => Vec::<SpacePermission>::from_json(val)?
                .into_iter()
                .collect(),
        };
        let strict_ingress_reject = match obj.get("strict_ingress_reject") {
            None | Some(JsonValue::Null) => false,
            Some(val) => bool::from_json(val)?,
        };
        let expires_at_ms = match obj.get("expires_at_ms") {
            None | Some(JsonValue::Null) => None,
            Some(val) => Some(i64::from_json(val)?),
        };
        let revoked = match obj.get("revoked") {
            None | Some(JsonValue::Null) => false,
            Some(val) => bool::from_json(val)?,
        };
        Ok(Self {
            key_id: String::from_json(key_id)?,
            token_blake3_hex: String::from_json(tok)?,
            allowed_spaces,
            permissions,
            strict_ingress_reject,
            expires_at_ms,
            revoked,
        })
    }
}

impl fmt::Debug for ScopedKeyRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedKeyRecord")
            .field("key_id", &self.key_id)
            .field("token_blake3_hex", &"[BLAKE3_DIGEST]")
            .field("allowed_spaces", &self.allowed_spaces)
            .field("permissions", &self.permissions)
            .field("strict_ingress_reject", &self.strict_ingress_reject)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("revoked", &self.revoked)
            .finish()
    }
}

impl ScopedKeyRecord {
    #[must_use]
    pub fn from_plaintext_token(
        key_id: impl Into<String>,
        plaintext_token: &str,
        allowed_spaces: impl IntoIterator<Item = String>,
        permissions: impl IntoIterator<Item = SpacePermission>,
        strict_ingress_reject: bool,
    ) -> Self {
        let spaces = allowed_spaces
            .into_iter()
            .map(|s| s.trim().into())
            .filter(|s: &String| !s.is_empty())
            .collect();
        Self {
            key_id: key_id.into(),
            token_blake3_hex: hash_bearer_token_blake3_hex(plaintext_token),
            allowed_spaces: spaces,
            permissions: permissions.into_iter().collect(),
            strict_ingress_reject,
            expires_at_ms: None,
            revoked: false,
        }
    }

    #[must_use]
    pub fn is_active_at(&self, now_ms: i64) -> bool {
        let h = &self.token_blake3_hex;
        !self.revoked
            && !self.key_id.trim().is_empty()
            && h.len() == 64
            && h.bytes().all(|b| b.is_ascii_hexdigit())
            && !self.expires_at_ms.is_some_and(|exp| now_ms >= exp)
            && !self.permissions.is_empty()
            && !self.allowed_spaces.is_empty()
    }
}

#[must_use]
pub fn hash_bearer_token_blake3_hex(raw_token: &str) -> String {
    blake3::hash(raw_token.trim().as_bytes())
        .to_hex()
        .to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthFailure {
    MissingOrInvalid,
    Revoked,
    Expired,
}

impl AuthFailure {
    #[must_use]
    pub const fn reason_label(self) -> &'static str {
        match self {
            Self::MissingOrInvalid => "invalid_bearer",
            Self::Revoked => "revoked_bearer",
            Self::Expired => "expired_bearer",
        }
    }
}

#[derive(Clone, Debug)]
pub struct AuthPolicyTable {
    pub keys: Vec<ScopedKeyRecord>,
    pub allow_loopback_unauthenticated: bool,
    pub strict_ingress_reject_default: bool,
}

impl Default for AuthPolicyTable {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            allow_loopback_unauthenticated: true,
            strict_ingress_reject_default: false,
        }
    }
}

impl ToJson for AuthPolicyTable {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("keys".into(), self.keys.to_json());
        m.insert(
            "allow_loopback_unauthenticated".into(),
            self.allow_loopback_unauthenticated.to_json(),
        );
        m.insert(
            "strict_ingress_reject_default".into(),
            self.strict_ingress_reject_default.to_json(),
        );
        JsonValue::Object(m)
    }
}

impl FromJson for AuthPolicyTable {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let obj = v
            .as_object()
            .ok_or_else(|| JsonError::new("expected object for AuthPolicyTable"))?;
        let keys = match obj.get("keys") {
            None | Some(JsonValue::Null) => Vec::new(),
            Some(val) => Vec::<ScopedKeyRecord>::from_json(val)?,
        };
        let allow_loopback_unauthenticated = match obj.get("allow_loopback_unauthenticated") {
            None | Some(JsonValue::Null) => true,
            Some(val) => bool::from_json(val)?,
        };
        let strict_ingress_reject_default = match obj.get("strict_ingress_reject_default") {
            None | Some(JsonValue::Null) => false,
            Some(val) => bool::from_json(val)?,
        };
        Ok(Self {
            keys,
            allow_loopback_unauthenticated,
            strict_ingress_reject_default,
        })
    }
}

impl AuthPolicyTable {
    #[must_use]
    pub fn enforced(keys: Vec<ScopedKeyRecord>) -> Self {
        Self {
            keys,
            allow_loopback_unauthenticated: false,
            strict_ingress_reject_default: false,
        }
    }

    #[must_use]
    pub fn is_enforced(&self) -> bool {
        !self.keys.is_empty() || !self.allow_loopback_unauthenticated
    }

    #[must_use]
    pub fn requires_auth(&self, legacy_token: Option<&str>) -> bool {
        self.is_enforced() || legacy_token.is_some()
    }

    #[must_use]
    pub fn has_active_keys(&self, now_ms: i64) -> bool {
        self.keys.iter().any(|k| k.is_active_at(now_ms))
    }

    pub fn authenticate_bearer(
        &self,
        raw_token: &str,
        now_ms: i64,
    ) -> Result<CallerContext, AuthFailure> {
        let trimmed = raw_token.trim();
        if trimmed.is_empty() {
            return Err(AuthFailure::MissingOrInvalid);
        }
        let cand = hash_bearer_token_blake3_hex(trimmed);
        let mut matched: Option<&ScopedKeyRecord> = None;
        for rec in &self.keys {
            let exp = rec.token_blake3_hex.to_ascii_lowercase();
            let digest_ok = exp.len() == 64 && constant_time_eq(cand.as_bytes(), exp.as_bytes());
            if digest_ok && matched.is_none() {
                matched = Some(rec);
            }
        }
        let rec = matched.ok_or(AuthFailure::MissingOrInvalid)?;
        if rec.revoked {
            return Err(AuthFailure::Revoked);
        }
        if rec.expires_at_ms.is_some_and(|e| now_ms >= e) {
            return Err(AuthFailure::Expired);
        }
        if rec.key_id.trim().is_empty()
            || rec.permissions.is_empty()
            || rec.allowed_spaces.is_empty()
        {
            return Err(AuthFailure::MissingOrInvalid);
        }
        let allow_all_spaces =
            rec.permissions.contains(&SpacePermission::Admin) && rec.allowed_spaces.contains("*");
        let allowed_spaces = rec
            .allowed_spaces
            .iter()
            .filter(|s| s.as_str() != "*")
            .cloned()
            .collect();
        Ok(CallerContext {
            key_id: rec.key_id.clone(),
            allow_all_spaces,
            allowed_spaces,
            permissions: rec.permissions.clone(),
            strict_ingress_reject: rec.strict_ingress_reject,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallerContext {
    pub key_id: String,
    pub allowed_spaces: BTreeSet<String>,
    pub allow_all_spaces: bool,
    pub permissions: BTreeSet<SpacePermission>,
    pub strict_ingress_reject: bool,
}

impl CallerContext {
    #[must_use]
    pub fn local_admin() -> Self {
        Self::local_admin_with_strict(false)
    }

    #[must_use]
    pub fn local_admin_with_strict(strict_ingress_reject: bool) -> Self {
        Self {
            key_id: "local-admin".into(),
            allowed_spaces: BTreeSet::new(),
            allow_all_spaces: true,
            permissions: SpacePermission::all(),
            strict_ingress_reject,
        }
    }

    #[must_use]
    pub fn has_permission(&self, perm: SpacePermission) -> bool {
        self.permissions.contains(&perm) || self.permissions.contains(&SpacePermission::Admin)
    }

    #[must_use]
    pub fn allows_space(&self, space_id: &str) -> bool {
        self.allow_all_spaces
            || (!space_id.trim().is_empty() && self.allowed_spaces.contains(space_id.trim()))
    }

    pub fn require_permission(&self, perm: SpacePermission) -> Result<(), String> {
        self.has_permission(perm)
            .then_some(())
            .ok_or_else(|| format!("forbidden: caller lacks '{}' permission", perm.as_str()))
    }

    pub fn require(&self, space_id: &str, perm: SpacePermission) -> Result<(), String> {
        self.require_permission(perm)?;
        self.allows_space(space_id)
            .then_some(())
            .ok_or_else(|| "forbidden: caller is not authorized for requested space".into())
    }

    #[must_use]
    pub fn filter_spaces(&self, spaces: Vec<String>) -> Vec<String> {
        if self.allow_all_spaces {
            return spaces;
        }
        spaces
            .into_iter()
            .filter(|sp| self.allowed_spaces.contains(sp.trim()))
            .collect()
    }
}
