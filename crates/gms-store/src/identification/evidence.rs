// SPDX-License-Identifier: AGPL-3.0-or-later

//! Resolve names and sidecars against the current library before ranking.

use gms_arr::{
    hints::{self, Source, Value},
    identify::{Evidence, Hint},
    nfo::Kind,
};
use sqlx::PgConnection;
use uuid::Uuid;

use super::{
    Error,
    location::{Documents, Location},
};
use crate::{candidates, catalog::ItemKind, episode_slot};

pub(super) struct Candidates {
    pub hints: Vec<Hint<Uuid>>,
    pub incomplete: bool,
}

pub(super) async fn collect(
    db: &mut PgConnection,
    file: Uuid,
    source: &Location,
    documents: Documents,
) -> Result<Candidates, Error> {
    let mut result = Candidates {
        hints: Vec::new(),
        incomplete: documents.issue.is_some(),
    };
    let file_kind = if source.movie {
        ItemKind::Movie
    } else {
        ItemKind::Episode
    };
    let filename = source
        .relative_path
        .rsplit('/')
        .next()
        .ok_or(Error::Invalid)?;
    let slot = episode_slot::single(filename);
    let mut values = Vec::new();
    for hint in hints::from_path(&source.relative_path).map_err(|_| Error::Invalid)? {
        let kind = if !source.movie && matches!(hint.source, Source::Folder(_)) {
            ItemKind::Series
        } else {
            file_kind
        };
        values.push((kind, hint.value, Evidence::ExplicitId));
    }
    for document in documents.file.iter().chain(documents.series.iter()) {
        let kind = if document.kind == Kind::TvShow {
            ItemKind::Series
        } else {
            file_kind
        };
        values.extend(document.values().map(|value| (kind, value, Evidence::Nfo)));
    }
    // Bound the number of lookups even when every directory carries tags.
    // Never auto-assign from a partial list of explicit IDs.
    if values.len() > 160 {
        result.incomplete = true;
    }
    for (kind, value, origin) in values.into_iter().take(160) {
        let evidence = if matches!(value, Value::TitleYear { .. }) {
            Evidence::TitleYear
        } else {
            origin
        };
        let items = candidates::lookup(db, source.library_id, kind, value).await?;
        let ids = if kind == ItemKind::Series {
            match slot {
                Some(slot) => episode_slot::episodes(db, source.library_id, &items, slot).await?,
                None => Vec::new(),
            }
        } else {
            items
        };
        if ids.is_empty() && evidence != Evidence::TitleYear {
            result.incomplete = true;
        }
        result.hints.extend(ids.into_iter().map(|candidate| Hint {
            candidate,
            evidence,
        }));
    }
    let previous: Vec<Uuid> = sqlx::query_scalar(
        "SELECT item_id FROM plex_file_hints WHERE file_id=$1 AND library_id=$2 AND kind=$3",
    )
    .bind(file)
    .bind(source.library_id)
    .bind(file_kind)
    .fetch_all(db)
    .await?;
    result
        .hints
        .extend(previous.into_iter().map(|candidate| Hint {
            candidate,
            evidence: Evidence::Plex,
        }));
    Ok(result)
}
