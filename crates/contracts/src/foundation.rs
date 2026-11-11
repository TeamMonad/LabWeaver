use std::fmt::{Display, Formatter};
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
};
use time::{OffsetDateTime, UtcOffset};
use uuid::Uuid;

macro_rules! typed_id {
    ($name:ident) => {
        #[doc = concat!("Strongly typed UUIDv7 identifier for `", stringify!($name), "`.")]
        #[derive(Clone, Copy, Debug, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd)]
        pub struct $name(#[schemars(with = "String")] Uuid);

        impl $name {
            /// Generates a time-ordered UUIDv7 identity.
            #[must_use]
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }

            /// Returns the underlying UUID.
            #[must_use]
            pub const fn as_uuid(self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl Display for $name {
            fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
                Display::fmt(&self.0, formatter)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(value).map(Self)
            }
        }

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                serializer.serialize_str(&self.0.hyphenated().to_string())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let value = String::deserialize(deserializer)?;
                let uuid = Uuid::parse_str(&value).map_err(serde::de::Error::custom)?;
                if uuid.get_version_num() != 7 {
                    return Err(serde::de::Error::custom("public identifier must be UUIDv7"));
                }
                Ok(Self(uuid))
            }
        }
    };
}

typed_id!(ActorId);
typed_id!(ArtifactId);
typed_id!(OperationId);
typed_id!(ProjectId);

/// Monotonic aggregate revision. Zero is never a persisted revision.
#[derive(Clone, Copy, Debug, Eq, JsonSchema, Ord, PartialEq, PartialOrd, Serialize)]
#[schemars(extend("minimum" = 1))]
#[serde(transparent)]
pub struct Revision(u64);

impl Revision {
    /// Creates a non-zero revision.
    pub fn new(value: u64) -> Result<Self, FoundationError> {
        if value == 0 {
            return Err(FoundationError::ZeroRevision);
        }
        Ok(Self(value))
    }

    /// Returns the numeric revision.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl<'de> Deserialize<'de> for Revision {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::new(u64::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// UTC timestamp serialized with a literal `Z` and millisecond precision.
#[derive(Clone, Copy, Debug, Eq, JsonSchema, Ord, PartialEq, PartialOrd)]
#[schemars(with = "String", extend("format" = "date-time"))]
pub struct UtcTimestamp(OffsetDateTime);

impl UtcTimestamp {
    /// Creates an exact UTC millisecond timestamp without a string round trip.
    pub fn from_utc(value: OffsetDateTime) -> Result<Self, FoundationError> {
        if value.offset() != UtcOffset::UTC || !value.nanosecond().is_multiple_of(1_000_000) {
            return Err(FoundationError::InvalidTimestamp);
        }
        Ok(Self(value))
    }

    /// Returns the timestamp value.
    #[must_use]
    pub const fn get(self) -> OffsetDateTime {
        self.0
    }
}

impl Display for UtcTimestamp {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            self.0.year(),
            u8::from(self.0.month()),
            self.0.day(),
            self.0.hour(),
            self.0.minute(),
            self.0.second(),
            self.0.nanosecond() / 1_000_000
        )
    }
}

impl FromStr for UtcTimestamp {
    type Err = FoundationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let bytes = value.as_bytes();
        if bytes.len() != 24
            || bytes[19] != b'.'
            || bytes[23] != b'Z'
            || !bytes[20..23].iter().all(u8::is_ascii_digit)
        {
            return Err(FoundationError::InvalidTimestamp);
        }
        let parsed = OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
            .map_err(|_| FoundationError::InvalidTimestamp)?;
        if !parsed.nanosecond().is_multiple_of(1_000_000) {
            return Err(FoundationError::InvalidTimestamp);
        }
        Ok(Self(parsed))
    }
}

impl Serialize for UtcTimestamp {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for UtcTimestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Immutable object-store identity without a machine-local path or credential.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArtifactRef {
    /// Stable metadata identity resolved by the owning service.
    pub artifact_id: ArtifactId,
    /// Explicit object-store binding from deployment configuration.
    pub store_binding: String,
    /// Immutable backend object version.
    pub object_version: String,
    /// Raw object length.
    pub size_bytes: u64,
    /// Registered media type.
    pub media_type: String,
}

/// Parses a JSON boundary document while rejecting duplicate object keys before typed decoding.
///
/// Service adapters and event consumers must use this entry point instead of decoding directly
/// with `serde_json`, whose default map representation cannot report duplicate keys.
pub fn parse_strict_json<T: serde::de::DeserializeOwned>(
    input: &[u8],
) -> Result<T, FoundationError> {
    // Run a structural pass solely to detect duplicate object keys. Decode the typed value from
    // the original bytes afterwards so custom deserializers, numeric representations, and
    // borrowed-value semantics remain exactly those provided by serde_json.
    let mut duplicate_checker = serde_json::Deserializer::from_slice(input);
    let _ = de::Deserializer::deserialize_any(&mut duplicate_checker, StrictJsonValueVisitor)
        .map_err(|error| FoundationError::InvalidJson(error.to_string()))?;
    duplicate_checker
        .end()
        .map_err(|error| FoundationError::InvalidJson(error.to_string()))?;
    let mut deserializer = serde_json::Deserializer::from_slice(input);
    let value = <T as serde::Deserialize>::deserialize(&mut deserializer)
        .map_err(|error| FoundationError::InvalidJson(error.to_string()))?;
    deserializer
        .end()
        .map_err(|error| FoundationError::InvalidJson(error.to_string()))?;
    Ok(value)
}

struct StrictJsonValueSeed;

impl<'de> DeserializeSeed<'de> for StrictJsonValueSeed {
    type Value = serde_json::Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictJsonValueVisitor)
    }
}

struct StrictJsonValueVisitor;

impl<'de> Visitor<'de> for StrictJsonValueVisitor {
    type Value = serde_json::Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value with unique object keys")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Number(value.into()))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Number(value.into()))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        serde_json::Number::from_f64(value)
            .map(serde_json::Value::Number)
            .ok_or_else(|| E::custom("non-finite JSON number"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(serde_json::Value::String(value.to_owned()))
    }

    fn visit_borrowed_str<E>(self, value: &'de str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        self.visit_str(value)
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(serde_json::Value::String(value))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Null)
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element_seed(StrictJsonValueSeed)? {
            values.push(value);
        }
        Ok(serde_json::Value::Array(values))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut object = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(de::Error::custom("duplicate JSON object key"));
            }
            let value = map.next_value_seed(StrictJsonValueSeed)?;
            object.insert(key, value);
        }
        Ok(serde_json::Value::Object(object))
    }
}

/// Shared scalar validation failure.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum FoundationError {
    #[error("revision must be non-zero")]
    ZeroRevision,
    #[error("timestamp must be UTC RFC3339 with millisecond precision")]
    InvalidTimestamp,
    #[error("invalid strict JSON document: {0}")]
    InvalidJson(String),
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::{ProjectId, UtcTimestamp, parse_strict_json};

    #[test]
    fn identifiers_round_trip_and_reject_uuid_v4() -> Result<(), Box<dyn std::error::Error>> {
        let id = ProjectId::new();
        let json = serde_json::to_string(&id)?;
        assert_eq!(serde_json::from_str::<ProjectId>(&json)?, id);
        assert!(
            serde_json::from_str::<ProjectId>(r#""67e55044-10b1-426f-9247-bb680e5fe0c8""#).is_err()
        );
        Ok(())
    }

    #[test]
    fn strict_wire_scalars_reject_ambiguous_values() {
        assert!(UtcTimestamp::from_str("2026-07-14T00:00:00.000Z").is_ok());
        assert!(UtcTimestamp::from_str("2026-07-14T00:00:00Z").is_err());
        assert!(UtcTimestamp::from_str("2026-07-14T00:00:00.0001Z").is_err());
        assert!(UtcTimestamp::from_str("2026-07-14T08:00:00+08:00").is_err());
    }

    #[test]
    fn strict_json_rejects_unknown_fields_and_trailing_input() {
        #[derive(Debug, serde::Deserialize, PartialEq)]
        #[serde(deny_unknown_fields)]
        struct Input {
            value: u64,
        }

        assert!(matches!(
            parse_strict_json::<Input>(br#"{"value":1}"#),
            Ok(Input { value: 1 })
        ));
        assert!(parse_strict_json::<Input>(br#"{"value":1,"future":2}"#).is_err());
        assert!(parse_strict_json::<Input>(br#"{"value":1}{}"#).is_err());
    }

    #[test]
    fn strict_json_rejects_duplicate_object_keys() {
        #[derive(Debug, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct Input {
            value: u64,
        }

        assert!(parse_strict_json::<Input>(br#"{"value":1,"value":2}"#).is_err());
        assert!(
            parse_strict_json::<serde_json::Value>(br#"{"nested":{"value":1,"value":2}}"#).is_err()
        );
    }

    #[test]
    fn strict_json_preserves_normal_numbers_and_arrays() {
        #[derive(Debug, serde::Deserialize, PartialEq)]
        struct Input {
            values: Vec<u64>,
            ratio: f64,
        }

        assert_eq!(
            parse_strict_json::<Input>(br#"{"values":[1,2,3],"ratio":1.25}"#),
            Ok(Input {
                values: vec![1, 2, 3],
                ratio: 1.25,
            })
        );
    }
}
