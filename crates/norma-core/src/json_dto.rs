use std::collections::BTreeMap;

use crate::json::{
    FromJson, JsonError, JsonNumber, JsonValue, ToJson, write_json_escaped_str, write_json_value,
};

#[path = "json_dto_core.rs"]
mod core_dtos;
#[path = "json_dto_domain.rs"]
mod domain;
#[path = "json_dto_eval.rs"]
mod eval_dtos;
#[path = "json_dto_extra.rs"]
mod extra;

pub(crate) fn as_obj<'a>(
    v: &'a JsonValue,
    ty: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, JsonError> {
    v.as_object()
        .ok_or_else(|| JsonError::new(format!("expected object for {ty}")))
}

pub(crate) fn req_str<'a>(v: &'a JsonValue, ty: &str) -> Result<&'a str, JsonError> {
    v.as_str()
        .ok_or_else(|| JsonError::new(format!("expected string for {ty}")))
}

pub(crate) fn req_field<T: FromJson>(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    ty: &str,
) -> Result<T, JsonError> {
    let val = map
        .get(key)
        .ok_or_else(|| JsonError::new(format!("missing field '{key}' on {ty}")))?;
    T::from_json(val).map_err(|e| JsonError::new(format!("{ty}.{key}: {e}")))
}

pub(crate) fn opt_field<T: FromJson>(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    ty: &str,
) -> Result<Option<T>, JsonError> {
    match map.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(val) => T::from_json(val)
            .map(Some)
            .map_err(|e| JsonError::new(format!("{ty}.{key}: {e}"))),
    }
}

pub(crate) fn write_field_val<T: ToJson>(out: &mut String, first: &mut bool, key: &str, val: &T) {
    if !*first {
        out.push(',');
    }
    *first = false;
    write_json_escaped_str(out, key);
    out.push(':');
    val.write_json(out);
}

pub(crate) fn write_opt_field_skip_none<T: ToJson>(
    out: &mut String,
    first: &mut bool,
    key: &str,
    val: &Option<T>,
) {
    if let Some(inner) = val {
        write_field_val(out, first, key, inner);
    }
}

macro_rules! impl_json_str_enum {
    ($ty:ty, $name:literal, $to_str:expr, $from_str:expr) => {
        impl ToJson for $ty {
            fn to_json(&self) -> JsonValue {
                JsonValue::String(($to_str)(self).to_owned())
            }

            fn write_json(&self, out: &mut String) {
                write_json_escaped_str(out, ($to_str)(self));
            }
        }

        impl FromJson for $ty {
            fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
                let s = req_str(v, $name)?;
                ($from_str)(s)
                    .ok_or_else(|| JsonError::new(format!("invalid {} variant '{s}'", $name)))
            }
        }
    };
}

macro_rules! impl_json_struct {
    ($ty:ty, $name:literal { $($field:ident),+ $(,)? }) => {
        impl ToJson for $ty {
            fn to_json(&self) -> JsonValue {
                let mut map = ::std::collections::BTreeMap::new();
                $(
                    map.insert(stringify!($field).to_owned(), self.$field.to_json());
                )+
                JsonValue::Object(map)
            }

            fn write_json(&self, out: &mut String) {
                out.push('{');
                let mut first = true;
                $(
                    $crate::json_dto::write_field_val(
                        out,
                        &mut first,
                        stringify!($field),
                        &self.$field,
                    );
                )+
                out.push('}');
            }
        }

        impl FromJson for $ty {
            fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
                let map = $crate::json_dto::as_obj(v, $name)?;
                Ok(Self {
                    $(
                        $field: $crate::json_dto::req_field(map, stringify!($field), $name)?,
                    )+
                })
            }
        }
    };
}

pub(crate) use impl_json_str_enum;
pub(crate) use impl_json_struct;

impl ToJson for JsonValue {
    fn to_json(&self) -> JsonValue {
        self.clone()
    }
    fn write_json(&self, out: &mut String) {
        write_json_value(out, self);
    }
}

impl FromJson for JsonValue {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        Ok(v.clone())
    }
}

impl ToJson for bool {
    fn to_json(&self) -> JsonValue {
        JsonValue::Bool(*self)
    }
    fn write_json(&self, out: &mut String) {
        out.push_str(if *self { "true" } else { "false" });
    }
}

impl FromJson for bool {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        v.as_bool()
            .ok_or_else(|| JsonError::new("expected boolean"))
    }
}

impl ToJson for String {
    fn to_json(&self) -> JsonValue {
        JsonValue::String(self.clone())
    }
    fn write_json(&self, out: &mut String) {
        write_json_escaped_str(out, self);
    }
}

impl FromJson for String {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        req_str(v, "String").map(str::to_owned)
    }
}

impl ToJson for str {
    fn to_json(&self) -> JsonValue {
        JsonValue::String(self.to_owned())
    }
    fn write_json(&self, out: &mut String) {
        write_json_escaped_str(out, self);
    }
}

impl<T: ToJson + ?Sized> ToJson for &T {
    fn to_json(&self) -> JsonValue {
        (**self).to_json()
    }
    fn write_json(&self, out: &mut String) {
        (**self).write_json(out);
    }
}

impl ToJson for i64 {
    fn to_json(&self) -> JsonValue {
        JsonValue::Number(JsonNumber::Int(*self))
    }
}

impl FromJson for i64 {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        v.as_i64().ok_or_else(|| JsonError::new("expected i64"))
    }
}

impl ToJson for i32 {
    fn to_json(&self) -> JsonValue {
        JsonValue::Number(JsonNumber::Int(i64::from(*self)))
    }
}

impl FromJson for i32 {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let n = v.as_i64().ok_or_else(|| JsonError::new("expected i32"))?;
        Self::try_from(n).map_err(|_| JsonError::new("i32 out of range"))
    }
}

impl ToJson for u64 {
    fn to_json(&self) -> JsonValue {
        JsonValue::Number(JsonNumber::Uint(*self))
    }
}

impl FromJson for u64 {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        v.as_u64().ok_or_else(|| JsonError::new("expected u64"))
    }
}

impl ToJson for usize {
    fn to_json(&self) -> JsonValue {
        JsonValue::Number(JsonNumber::Uint(*self as u64))
    }
}

impl FromJson for usize {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let n = v.as_u64().ok_or_else(|| JsonError::new("expected usize"))?;
        Self::try_from(n).map_err(|_| JsonError::new("usize out of range"))
    }
}

impl ToJson for u32 {
    fn to_json(&self) -> JsonValue {
        JsonValue::Number(JsonNumber::Uint(u64::from(*self)))
    }
}

impl FromJson for u32 {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let n = v.as_u64().ok_or_else(|| JsonError::new("expected u32"))?;
        Self::try_from(n).map_err(|_| JsonError::new("u32 out of range"))
    }
}

impl ToJson for u16 {
    fn to_json(&self) -> JsonValue {
        JsonValue::Number(JsonNumber::Uint(u64::from(*self)))
    }
}

impl FromJson for u16 {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let n = v.as_u64().ok_or_else(|| JsonError::new("expected u16"))?;
        Self::try_from(n).map_err(|_| JsonError::new("u16 out of range"))
    }
}

impl ToJson for u8 {
    fn to_json(&self) -> JsonValue {
        JsonValue::Number(JsonNumber::Uint(u64::from(*self)))
    }
}

impl FromJson for u8 {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let n = v.as_u64().ok_or_else(|| JsonError::new("expected u8"))?;
        Self::try_from(n).map_err(|_| JsonError::new("u8 out of range"))
    }
}

impl ToJson for f64 {
    fn to_json(&self) -> JsonValue {
        JsonValue::from(*self)
    }
}

impl FromJson for f64 {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        v.as_f64().ok_or_else(|| JsonError::new("expected f64"))
    }
}

impl<T: ToJson> ToJson for Option<T> {
    fn to_json(&self) -> JsonValue {
        match self {
            Some(inner) => inner.to_json(),
            None => JsonValue::Null,
        }
    }
    fn write_json(&self, out: &mut String) {
        match self {
            Some(inner) => inner.write_json(out),
            None => out.push_str("null"),
        }
    }
}

impl<T: FromJson> FromJson for Option<T> {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        if v.is_null() {
            Ok(None)
        } else {
            T::from_json(v).map(Some)
        }
    }
}

impl<T: ToJson> ToJson for Vec<T> {
    fn to_json(&self) -> JsonValue {
        JsonValue::Array(self.iter().map(ToJson::to_json).collect())
    }
    fn write_json(&self, out: &mut String) {
        out.push('[');
        for (i, item) in self.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            item.write_json(out);
        }
        out.push(']');
    }
}

impl<T: FromJson> FromJson for Vec<T> {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let arr = v
            .as_array()
            .ok_or_else(|| JsonError::new("expected array"))?;
        arr.iter().map(T::from_json).collect()
    }
}

impl<A: ToJson, B: ToJson> ToJson for (A, B) {
    fn to_json(&self) -> JsonValue {
        JsonValue::Array(vec![self.0.to_json(), self.1.to_json()])
    }
    fn write_json(&self, out: &mut String) {
        out.push('[');
        self.0.write_json(out);
        out.push(',');
        self.1.write_json(out);
        out.push(']');
    }
}

impl<A: FromJson, B: FromJson> FromJson for (A, B) {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let arr = v
            .as_array()
            .ok_or_else(|| JsonError::new("expected 2-tuple array"))?;
        if arr.len() != 2 {
            return Err(JsonError::new("expected 2-tuple array"));
        }
        Ok((A::from_json(&arr[0])?, B::from_json(&arr[1])?))
    }
}

impl<T: ToJson, const N: usize> ToJson for [T; N] {
    fn to_json(&self) -> JsonValue {
        JsonValue::Array(self.iter().map(ToJson::to_json).collect())
    }
    fn write_json(&self, out: &mut String) {
        out.push('[');
        for (i, item) in self.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            item.write_json(out);
        }
        out.push(']');
    }
}

impl FromJson for [u8; 32] {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let arr = v
            .as_array()
            .ok_or_else(|| JsonError::new("expected [u8; 32] array"))?;
        if arr.len() != 32 {
            return Err(JsonError::new("expected 32-byte array"));
        }
        let mut out = [0u8; 32];
        for (dst, src) in out.iter_mut().zip(arr.iter()) {
            *dst = u8::from_json(src)?;
        }
        Ok(out)
    }
}

impl<V: ToJson> ToJson for BTreeMap<String, V> {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        for (k, v) in self {
            map.insert(k.clone(), v.to_json());
        }
        JsonValue::Object(map)
    }
}

impl<K: AsRef<str>, V: ToJson, S> ToJson for std::collections::HashMap<K, V, S> {
    fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        for (k, v) in self {
            map.insert(k.as_ref().to_owned(), v.to_json());
        }
        JsonValue::Object(map)
    }
}

impl<V: FromJson> FromJson for BTreeMap<String, V> {
    fn from_json(v: &JsonValue) -> Result<Self, JsonError> {
        let obj = as_obj(v, "BTreeMap")?;
        let mut out = Self::new();
        for (k, val) in obj {
            out.insert(k.clone(), V::from_json(val)?);
        }
        Ok(out)
    }
}

#[cfg(test)]
#[path = "json_dto_test.rs"]
mod tests;
