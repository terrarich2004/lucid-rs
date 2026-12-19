//! Shared D-Bus (`zbus`) variant extraction and error formatting helpers.

use zbus::{OwnedVariant, Variant};

/// Unwrap nested `Variant(Variant(...))` layers to the innermost `Variant`.
#[must_use]
pub fn unwrap_val<'a>(mut v: &'a Variant<'a>) -> &'a Variant<'a> {
    while let Variant::Variant(inner) = v {
        v = inner;
    }
    v
}

#[must_use]
pub fn val_str(v: &OwnedVariant) -> Option<String> {
    match unwrap_val(v) {
        Variant::Str(s) => Some(s.as_str().to_owned()),
        _ => None,
    }
}

#[must_use]
pub fn val_bool(v: &OwnedVariant) -> Option<bool> {
    match unwrap_val(v) {
        Variant::Bool(b) => Some(*b),
        _ => None,
    }
}

#[must_use]
pub fn val_u32(v: &OwnedVariant) -> Option<u32> {
    match unwrap_val(v) {
        Variant::U32(n) => Some(*n),
        Variant::I32(n) => u32::try_from(*n).ok(),
        Variant::U64(n) => u32::try_from(*n).ok(),
        _ => None,
    }
}

#[must_use]
pub fn val_i64(v: &OwnedVariant) -> Option<i64> {
    match unwrap_val(v) {
        Variant::I64(n) => Some(*n),
        Variant::U64(n) => i64::try_from(*n).ok(),
        Variant::I32(n) => Some(i64::from(*n)),
        Variant::U32(n) => Some(i64::from(*n)),
        _ => None,
    }
}

#[must_use]
pub fn val_obj_path(v: &OwnedVariant) -> Option<String> {
    match unwrap_val(v) {
        Variant::ObjectPath(p) => Some(p.as_str().to_owned()),
        _ => None,
    }
}

#[must_use]
pub fn val_obj_paths(v: &OwnedVariant) -> Vec<String> {
    let Variant::Array(arr) = unwrap_val(v) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| match unwrap_val(item) {
            Variant::ObjectPath(p) => Some(p.as_str().to_owned()),
            _ => None,
        })
        .collect()
}

#[must_use]
pub fn val_str_list(v: &OwnedVariant) -> Vec<String> {
    let Variant::Array(arr) = unwrap_val(v) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| match unwrap_val(item) {
            Variant::Str(s) => Some(s.as_str().to_owned()),
            _ => None,
        })
        .collect()
}

#[must_use]
pub fn strip_dbus_error_msg(err: &zbus::Error) -> String {
    match err {
        zbus::Error::MethodError(_name, Some(msg), _) => msg.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::ObjectPath;

    #[test]
    fn extracts_unwrapped_variant_values() {
        let s: OwnedVariant = Variant::from("hello").try_into().unwrap();
        assert_eq!(val_str(&s).as_deref(), Some("hello"));

        let b: OwnedVariant = Variant::from(true).try_into().unwrap();
        assert_eq!(val_bool(&b), Some(true));

        let n: OwnedVariant = Variant::from(42u32).try_into().unwrap();
        assert_eq!(val_u32(&n), Some(42));
        assert_eq!(val_i64(&n), Some(42));

        let p: OwnedVariant = Variant::ObjectPath(ObjectPath::from_static_str_unchecked("/a/b"))
            .try_into()
            .unwrap();
        assert_eq!(val_obj_path(&p).as_deref(), Some("/a/b"));
    }
}
