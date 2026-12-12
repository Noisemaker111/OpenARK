//! Typed, zero-dependency environment-flag helpers plus the `env_flags!` macro.
//!
//! `env_is_one` preserves the exact `== Some("1")` semantics of the `ASA_NO_*`
//! kill switches used across the loaders/payloads.

use std::path::PathBuf;

/// Conversion from a raw environment value (and fallback) into a typed flag.
pub trait EnvFlagValue: Sized {
    fn from_env_value(value: Option<&str>, default: Self) -> Self;
}

impl EnvFlagValue for bool {
    fn from_env_value(value: Option<&str>, default: Self) -> Self {
        match value {
            None => default,
            Some(v) => match v.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => true,
                "0" | "false" | "no" | "off" | "" => false,
                _ => default,
            },
        }
    }
}

impl EnvFlagValue for u64 {
    fn from_env_value(value: Option<&str>, default: Self) -> Self {
        value.and_then(|v| v.trim().parse().ok()).unwrap_or(default)
    }
}

impl EnvFlagValue for usize {
    fn from_env_value(value: Option<&str>, default: Self) -> Self {
        value.and_then(|v| v.trim().parse().ok()).unwrap_or(default)
    }
}

impl EnvFlagValue for String {
    fn from_env_value(value: Option<&str>, default: Self) -> Self {
        value.map(str::to_string).unwrap_or(default)
    }
}

impl EnvFlagValue for Option<String> {
    fn from_env_value(value: Option<&str>, default: Self) -> Self {
        value.map(str::to_string).or(default)
    }
}

impl EnvFlagValue for Option<PathBuf> {
    fn from_env_value(value: Option<&str>, default: Self) -> Self {
        value.map(PathBuf::from).or(default)
    }
}

fn raw(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

/// Typed boolean flag: `1/true/yes/on` (case-insensitive) true, `0/false/no/off` false,
/// missing or unparsable -> `default`.
pub fn env_bool(key: &str, default: bool) -> bool {
    bool::from_env_value(raw(key).as_deref(), default)
}

/// Exact kill-switch check: true only when the value is exactly `"1"`.
pub fn env_is_one(key: &str) -> bool {
    raw(key).as_deref() == Some("1")
}

/// Unsigned flag; missing, negative, or unparsable -> `default`.
pub fn env_u64(key: &str, default: u64) -> u64 {
    u64::from_env_value(raw(key).as_deref(), default)
}

/// `usize` flag; missing, negative, or unparsable -> `default`.
pub fn env_usize(key: &str, default: usize) -> usize {
    usize::from_env_value(raw(key).as_deref(), default)
}

/// Raw string flag, if set.
pub fn env_str(key: &str) -> Option<String> {
    raw(key)
}

/// Raw path flag, if set.
pub fn env_path(key: &str) -> Option<PathBuf> {
    raw(key).map(PathBuf::from)
}

/// Declares a typed env-flag struct with `from_env()`, a pure testable
/// `from_lookup()`, and `KNOWN_KEYS` for typo/unknown-key linting.
///
/// ```ignore
/// env_flags! {
///     pub struct MyFlags {
///         enabled: bool => "MY_ENABLED" (default: false),
///         retries: u64 => "MY_RETRIES" (default: 3),
///         name: Option<String> => "MY_NAME" (default: None),
///     }
/// }
/// ```
#[macro_export]
macro_rules! env_flags {
    ($vis:vis struct $name:ident { $( $fvis:vis $field:ident : $ty:ty => $key:literal (default: $default:expr) ),* $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Eq)]
        $vis struct $name {
            $( $fvis $field: $ty, )*
        }
        impl $name {
            pub const KNOWN_KEYS: &'static [&'static str] = &[$($key),*];
            pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
                Self { $( $field: <$ty as $crate::flags::EnvFlagValue>::from_env_value(lookup($key).as_deref(), $default), )* }
            }
            pub fn from_env() -> Self {
                Self::from_lookup(|k| std::env::var(k).ok())
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn set_env(k: &str, v: &str) {
        // SAFETY: tests use unique keys and no other test reads these keys concurrently.
        unsafe { std::env::set_var(k, v) }
    }

    fn unset_env(k: &str) {
        // SAFETY: same as `set_env`.
        unsafe { std::env::remove_var(k) }
    }

    fn lookup<'a>(m: &'a HashMap<&'a str, &'a str>) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| m.get(k).map(|v| (*v).to_string())
    }

    #[test]
    fn env_is_one_is_exact() {
        let k = "ARK_CONTRACTS_TEST_IS_ONE";
        set_env(k, "1");
        assert!(env_is_one(k));
        for v in ["true", "01", " 1", "yes"] {
            set_env(k, v);
            assert!(!env_is_one(k), "{v:?}");
        }
        unset_env(k);
        assert!(!env_is_one(k));
    }

    #[test]
    fn typed_helpers_and_fallbacks() {
        let k = "ARK_CONTRACTS_TEST_TYPED";
        unset_env(k);
        assert!(!env_bool(k, false) && env_bool(k, true));
        assert_eq!(env_u64(k, 7), 7);
        assert_eq!(env_usize(k, 9), 9);
        assert_eq!(env_str(k), None);
        assert_eq!(env_path(k), None);
        set_env(k, "42");
        assert_eq!(env_u64(k, 7), 42);
        assert_eq!(env_usize(k, 9), 42);
        assert_eq!(env_str(k).as_deref(), Some("42"));
        assert_eq!(env_path(k), Some(PathBuf::from("42")));
        assert!(!env_bool(k, false) && env_bool(k, true)); // "42" is not a bool token -> default
        set_env(k, "not-a-number");
        assert_eq!(env_u64(k, 7), 7);
        assert_eq!(env_usize(k, 9), 9);
        set_env(k, "-3");
        assert_eq!(env_u64(k, 7), 7);
        set_env(k, "yes");
        assert!(env_bool(k, false));
        set_env(k, "OFF");
        assert!(!env_bool(k, true));
        unset_env(k);
    }

    crate::env_flags! {
        pub struct DemoFlags {
            pub enabled: bool => "DEMO_ENABLED" (default: false),
            pub retries: u64 => "DEMO_RETRIES" (default: 3),
            pub workers: usize => "DEMO_WORKERS" (default: 4),
            pub label: String => "DEMO_LABEL" (default: String::new()),
            pub name: Option<String> => "DEMO_NAME" (default: None),
            pub dir: Option<PathBuf> => "DEMO_DIR" (default: None),
        }
    }

    #[test]
    fn macro_from_lookup_defaults_and_known_keys() {
        let empty = HashMap::new();
        let f = DemoFlags::from_lookup(lookup(&empty));
        assert_eq!(
            f,
            DemoFlags {
                enabled: false,
                retries: 3,
                workers: 4,
                label: String::new(),
                name: None,
                dir: None
            }
        );
        assert_eq!(
            DemoFlags::KNOWN_KEYS,
            &[
                "DEMO_ENABLED",
                "DEMO_RETRIES",
                "DEMO_WORKERS",
                "DEMO_LABEL",
                "DEMO_NAME",
                "DEMO_DIR"
            ]
        );

        let mut m: HashMap<&str, &str> = HashMap::new();
        m.insert("DEMO_ENABLED", "true");
        m.insert("DEMO_RETRIES", "bogus");
        m.insert("DEMO_WORKERS", "16");
        m.insert("DEMO_LABEL", "hello");
        m.insert("DEMO_NAME", "world");
        m.insert("DEMO_DIR", "/tmp/x");
        let f = DemoFlags::from_lookup(lookup(&m));
        assert!(f.enabled);
        assert_eq!(f.retries, 3); // invalid number falls back to default
        assert_eq!(f.workers, 16);
        assert_eq!(f.label, "hello");
        assert_eq!(f.name.as_deref(), Some("world"));
        assert_eq!(f.dir, Some(PathBuf::from("/tmp/x")));
    }

    #[test]
    fn macro_from_env_reads_process_env() {
        set_env("DEMO_RETRIES", "11");
        assert_eq!(DemoFlags::from_env().retries, 11);
        unset_env("DEMO_RETRIES");
        assert_eq!(DemoFlags::from_env().retries, 3);
    }
}
