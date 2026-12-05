//! Timestamps written by .NET `System.Text.Json`.
//!
//! `DateTime.UtcNow` is written with `Z`, `DateTime.Now` with the local offset,
//! and a `DateTime` of kind `Unspecified` (e.g. read back from storage) with no
//! offset at all. The last one is taken as UTC.

pub mod lenient {
    use jiff::{Timestamp, civil, tz::TimeZone};
    use serde::{Deserialize, Deserializer, Serializer, de::Error as _};

    pub fn serialize<S: Serializer>(
        value: &Timestamp, serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Timestamp, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse(&text)
            .ok_or_else(|| D::Error::custom(format!("invalid timestamp {text:?}")))
    }

    /// RFC 3339 with `Z` or an offset; without an offset the time is UTC.
    pub fn parse(text: &str) -> Option<Timestamp> {
        if let Ok(value) = text.parse::<Timestamp>() {
            return Some(value);
        }
        let civil: civil::DateTime = text.parse().ok()?;
        TimeZone::UTC.to_timestamp(civil).ok()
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
            assert_eq!(utc.as_second(), naive.as_second());
        }

        #[test]
        fn rejects_garbage() {
            assert!(parse("yesterday").is_none());
        }
    }
}
