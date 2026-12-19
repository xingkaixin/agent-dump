//! Shared zero-DOM streaming JSON deserialization helpers for providers.

use std::borrow::Cow;

pub struct KeySeed;

impl<'de> serde::de::DeserializeSeed<'de> for KeySeed {
    type Value = Cow<'de, str>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Cow<'de, str>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a string key")
            }

            fn visit_borrowed_str<E>(
                self,
                v: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(Cow::Borrowed(v))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Cow::Owned(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(Cow::Owned(v))
            }
        }
        deserializer.deserialize_str(V)
    }
}

macro_rules! ignore_other {
    ($default:expr $(, $skip:ident)*) => {
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok($default)
        }
        $($crate::providers::serde_stream::ignore_other!(@extra $skip, $default);)*
    };
    (@extra int, $default:expr) => {
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok($default)
        }
    };
    (@extra bool, $default:expr) => {
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok($default)
        }
    };
    (@extra str, $default:expr) => {
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok($default)
        }
    };
    (@extra seq, $default:expr) => {
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok($default)
        }
    };
    (@extra map, $default:expr) => {
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            while map
                .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                .is_some()
            {}
            Ok($default)
        }
    };
}

pub(crate) use ignore_other;

pub struct OptStrSeed;

impl<'de> serde::de::DeserializeSeed<'de> for OptStrSeed {
    type Value = Option<Cow<'de, str>>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<Cow<'de, str>>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_borrowed_str<E>(
                self,
                v: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(Some(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Some(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(Some(Cow::Owned(v)))
            }

            ignore_other!(None, int, bool, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeSeed;

    #[test]
    fn key_seed_borrows_plain_strings_and_owns_escaped_strings() {
        let mut de = serde_json::Deserializer::from_str(r#""plain""#);
        let key = KeySeed.deserialize(&mut de).unwrap();
        assert!(matches!(key, Cow::Borrowed("plain")));

        let mut de = serde_json::Deserializer::from_str(r#""line1\nline2""#);
        let key = KeySeed.deserialize(&mut de).unwrap();
        assert!(matches!(key, Cow::Owned(ref s) if s == "line1\nline2"));
    }

    #[test]
    fn opt_str_seed_borrows_strings_skips_other_types_and_propagates_errors() {
        let mut de = serde_json::Deserializer::from_str(r#""hello""#);
        let val = OptStrSeed.deserialize(&mut de).unwrap();
        assert!(matches!(val, Some(Cow::Borrowed("hello"))));

        let mut de = serde_json::Deserializer::from_str(r#""a\"b""#);
        let val = OptStrSeed.deserialize(&mut de).unwrap();
        assert!(matches!(val, Some(Cow::Owned(ref s)) if s == r#"a"b"#));

        for json in [
            "null",
            "true",
            "false",
            "-42",
            "42",
            "3.5",
            r#"[1, "x", {"a": [true]}]"#,
            r#"{"k": [1, 2], "nested": {"v": null}}"#,
        ] {
            let mut de = serde_json::Deserializer::from_str(json);
            assert_eq!(OptStrSeed.deserialize(&mut de).unwrap(), None);
        }

        let mut de = serde_json::Deserializer::from_str(r#"{"k": [1, }"#);
        assert!(OptStrSeed.deserialize(&mut de).is_err());
    }

    #[test]
    fn ignore_other_supports_custom_int_visitors() {
        struct OptI64Seed;
        impl<'de> DeserializeSeed<'de> for OptI64Seed {
            type Value = Option<i64>;

            fn deserialize<D: serde::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                struct V;
                impl<'de> serde::de::Visitor<'de> for V {
                    type Value = Option<i64>;

                    fn expecting(
                        &self,
                        formatter: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        formatter.write_str("an optional integer")
                    }

                    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                        Ok(Some(v))
                    }

                    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                        Ok(i64::try_from(v).ok())
                    }

                    ignore_other!(None, bool, str, seq, map);
                }
                deserializer.deserialize_any(V)
            }
        }

        let mut de = serde_json::Deserializer::from_str("123");
        assert_eq!(OptI64Seed.deserialize(&mut de).unwrap(), Some(123));

        let mut de = serde_json::Deserializer::from_str("-7");
        assert_eq!(OptI64Seed.deserialize(&mut de).unwrap(), Some(-7));

        for json in ["null", "true", "1.5", r#""123""#, "[1]", r#"{"a": 1}"#] {
            let mut de = serde_json::Deserializer::from_str(json);
            assert_eq!(OptI64Seed.deserialize(&mut de).unwrap(), None);
        }
    }
}
