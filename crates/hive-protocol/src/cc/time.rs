//! Timestamps written by .NET `System.Text.Json`.
//!
//! `DateTime.UtcNow` is written with `Z`, `DateTime.Now` with the local offset,
//! and a `DateTime` of kind `Unspecified` (e.g. read back from storage) with no
//! offset at all. The last one is taken as UTC.

pub mod lenient {
    use chrono::{DateTime, NaiveDateTime, Utc};
    use serde::{Deserialize, Deserializer, Serializer, de::Error as _};

    pub fn serialize<S: Serializer>(
        value: &DateTime<Utc>, serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.to_rfc3339())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<DateTime<Utc>, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse(&text)
            .ok_or_else(|| D::Error::custom(format!("invalid timestamp {text:?}")))
    }

    pub fn parse(text: &str) -> Option<DateTime<Utc>> {
        if let Ok(value) = DateTime::parse_from_rfc3339(text) {
            return Some(value.with_timezone(&Utc));
        }
        NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
            .ok()
            .map(|value| value.and_utc())
    }

    #[cfg(test)]
    mod tests {
        use super::parse;

        #[test]
        fn accepts_utc_offset_and_naive() {
            let utc = parse("2026-12-05T10:15:30Z").unwrap();
            let offset = parse("2026-12-05T12:15:30+02:00").unwrap();
            let naive = parse("2026-12-05T10:15:30.1234567").unwrap();

            assert_eq!(utc, offset);
            assert_eq!(utc.timestamp(), naive.timestamp());
        }

        #[test]
        fn rejects_garbage() {
            assert!(parse("yesterday").is_none());
        }
    }
}
