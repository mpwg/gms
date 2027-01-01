// SPDX-License-Identifier: AGPL-3.0-or-later

//! A browser secret identifies a single step. Rotate it at the callback.
//! Hold the lock only while checking or moving a value out of the map.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
    time::Duration,
};

use axum::http::StatusCode;
use gms_auth::{issue_token, token_digest};
use tokio::time::Instant;

use super::{
    Purpose,
    provider::{Pending, Principal},
};
use crate::ApiResult;

const CAPACITY: usize = 128;
pub(super) const LIFETIME: u64 = 300;

pub(super) enum Step {
    Redirect {
        state: String,
        pending: Box<Pending>,
    },
    Confirm(Principal),
}

struct Flow {
    expires: Instant,
    purpose: Purpose,
    step: Step,
}

type Entries = HashMap<[u8; 32], Flow>;

#[derive(Default)]
pub(super) struct Flows(Mutex<Entries>);

impl Flows {
    fn live(&self) -> ApiResult<MutexGuard<'_, Entries>> {
        let mut entries = self.0.lock().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let now = Instant::now();
        entries.retain(|_, flow| flow.expires > now);
        Ok(entries)
    }

    pub(super) fn insert(
        &self,
        purpose: Purpose,
        step: Step,
        previous: Option<&str>,
    ) -> ApiResult<String> {
        let secret = issue_token().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let mut entries = self.live()?;
        if let Some(previous) = previous {
            entries.remove(&token_digest(previous));
        }
        if entries.len() >= CAPACITY {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let expires = Instant::now() + Duration::from_secs(LIFETIME);
        entries.insert(
            token_digest(&secret),
            Flow {
                expires,
                purpose,
                step,
            },
        );
        Ok(secret)
    }

    pub(super) fn exchange(&self, secret: &str, state: &str) -> ApiResult<(Purpose, Box<Pending>)> {
        let mut entries = self.live()?;
        let key = token_digest(secret);
        if let Some(Step::Redirect {
            state: expected, ..
        }) = entries.get(&key).map(|flow| &flow.step)
            && expected == state
            && let Some(Flow {
                purpose,
                step: Step::Redirect { pending, .. },
                ..
            }) = entries.remove(&key)
        {
            return Ok((purpose, pending));
        }
        Err(StatusCode::FORBIDDEN)
    }

    pub(super) fn view(&self, secret: &str) -> ApiResult<(Purpose, String, String)> {
        let entries = self.live()?;
        match entries.get(&token_digest(secret)) {
            Some(Flow {
                purpose,
                step: Step::Confirm(identity),
                ..
            }) => Ok((*purpose, identity.issuer.clone(), identity.subject.clone())),
            _ => Err(StatusCode::FORBIDDEN),
        }
    }

    pub(super) fn confirm(&self, secret: &str, purpose: Purpose) -> ApiResult<Principal> {
        let mut entries = self.live()?;
        let key = token_digest(secret);
        if let Some(Flow {
            purpose: expected,
            step: Step::Confirm(_),
            ..
        }) = entries.get(&key)
            && *expected == purpose
            && let Some(Flow {
                step: Step::Confirm(identity),
                ..
            }) = entries.remove(&key)
        {
            return Ok(identity);
        }
        Err(StatusCode::FORBIDDEN)
    }
}
