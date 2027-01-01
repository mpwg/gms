// SPDX-License-Identifier: AGPL-3.0-or-later

//! Versioned requests exchanged over the private server/worker socket.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const VERSION: u16 = 1;
pub const MAX_SEGMENTS: usize = 16_384;

/// Identity returned by the worker without inspecting any media or jobs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Health {
    pub component: String,
    pub version: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub version: u16,
    pub id: Uuid,
    pub source: String,
    pub identity: Identity,
    pub video: u64,
    pub audio: u64,
    pub start_ns: u64,
    pub target: Target,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub device: u64,
    pub inode: u64,
    pub bytes: u64,
    pub modified_ns: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    FragmentedMp4,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub version: u16,
    pub id: Uuid,
    pub state: State,
    /// Number of distinct fragments delivered, independent of request order.
    pub completed: u32,
    pub first_ns: u64,
    pub durations_ns: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Indexing,
    Ready,
    Failed,
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json, to_value};

    #[test]
    fn v1_only_accepts_media_instructions_and_file_identity() {
        let wire = json!({
            "version":1,"id":"00000000-0000-4000-8000-000000000001",
            "source":"films/test.mkv","video":1,"audio":3,"start_ns":4_000_000_000_u64,
            "identity":{"device":11,"inode":12,"bytes":134,"modified_ns":340},
            "target":"fragmented_mp4"
        });
        let job: Job = from_value(wire.clone()).unwrap();
        assert_eq!(job.version, VERSION);
        assert_eq!(job.audio, 3);
        assert_eq!(job.target, Target::FragmentedMp4);
        assert_eq!(to_value(job).unwrap(), wire);
        let mut extra = wire.clone();
        extra["user_token"] = json!("forbidden");
        assert!(from_value::<Job>(extra).is_err());
        let mut extra = wire;
        extra["identity"]["database_url"] = json!("forbidden");
        assert!(from_value::<Job>(extra).is_err());
    }
}
