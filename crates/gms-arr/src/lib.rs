// SPDX-License-Identifier: AGPL-3.0-or-later

//! Parse complete Radarr and Sonarr API v3 responses before changing a catalog.

use std::{fmt, marker::PhantomData};

use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, MapAccess, Visitor, value::MapAccessDeserializer},
};

pub mod hints;
pub mod identify;
pub mod nfo;
pub mod paths;
pub mod radarr;
pub mod sonarr;

/// Never include credentials, media paths or raw API responses in an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SnapshotError {
    #[error("invalid API response")]
    InvalidJson,
    #[error("invalid resource data")]
    InvalidData,
    #[error("conflicting resource identifiers")]
    Conflict,
    #[error("incomplete resource list")]
    Incomplete,
}

// Derived struct deserializers also accept positional arrays. An omitted or
// reordered field could then assign a file to a different resource.
#[derive(PartialEq)]
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a resource object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        deserializer.deserialize_map(Fields(PhantomData))
    }
}

fn records<T: DeserializeOwned>(bytes: &[u8]) -> Result<impl Iterator<Item = T>, SnapshotError> {
    let rows = serde_json::from_slice::<Vec<Object<T>>>(bytes).map_err(|error| {
        if error.is_data() {
            SnapshotError::InvalidData
        } else {
            SnapshotError::InvalidJson
        }
    })?;
    Ok(rows.into_iter().map(|Object(row)| row))
}
