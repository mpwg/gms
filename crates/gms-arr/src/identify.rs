// SPDX-License-Identifier: AGPL-3.0-or-later

//! Resolve a file's catalog identity from precomputed candidate IDs.

/// Declaration order is precedence for selection and for review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Evidence {
    /// An authoritative service mapping for this file.
    Managed,
    /// Confirmation of a candidate among the current hints.
    Manual,
    ExplicitId,
    Nfo,
    Plex,
    /// An exact title and year match, used only without stronger evidence.
    TitleYear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hint<T> {
    pub evidence: Evidence,
    pub candidate: T,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    New,
    Unchanged,
    /// Replace the file link only. All item state stays with the original ID.
    Reassigned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewReason {
    Missing,
    Ambiguous,
    Conflict,
}

#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub enum Decision<T> {
    Assign {
        candidate: T,
        evidence: Evidence,
        change: Change,
    },
    Review {
        reason: ReviewReason,
        hints: Vec<Hint<T>>,
    },
}

/// Resolve one file from a complete set of precomputed catalog IDs in one
/// library. Callers verify service authority and manual confirmations. An
/// incomplete lookup must go to review, e.g. by passing an empty list.
/// The previous target guards against silent changes.
///
/// Explicit IDs, NFO metadata and Plex links must agree for automatic
/// selection. A manual confirmation must match a listed candidate. A single
/// managed target takes precedence over all other evidence.
/// No decision authorizes moving playback history or user data between IDs.
pub fn decide<T: Copy + Ord>(previous: Option<T>, hints: &[Hint<T>]) -> Decision<T> {
    let mut hints = hints.to_vec();
    hints.sort_unstable();
    hints.dedup();
    let Hint {
        evidence,
        candidate,
    } = match select(previous, &hints) {
        Ok(selected) => selected,
        Err(reason) => return Decision::Review { reason, hints },
    };
    Decision::Assign {
        candidate,
        evidence,
        change: match previous {
            None => Change::New,
            Some(id) if candidate == id => Change::Unchanged,
            Some(_) => Change::Reassigned,
        },
    }
}

fn select<T: Copy + Eq>(previous: Option<T>, hints: &[Hint<T>]) -> Result<Hint<T>, ReviewReason> {
    let (&first, rest) = hints.split_first().ok_or(ReviewReason::Missing)?;
    // Sorted, distinct hints of equal priority must name different targets.
    if rest
        .first()
        .is_some_and(|next| next.evidence == first.evidence)
    {
        return Err(ReviewReason::Ambiguous);
    }
    match first.evidence {
        Evidence::Managed => {}
        Evidence::Manual => {
            if !rest.iter().any(|h| h.candidate == first.candidate) {
                return Err(ReviewReason::Conflict);
            }
        }
        Evidence::ExplicitId | Evidence::Nfo | Evidence::Plex | Evidence::TitleYear => {
            if previous.is_some_and(|id| id != first.candidate)
                || rest
                    .iter()
                    .any(|h| h.evidence != Evidence::TitleYear && h.candidate != first.candidate)
            {
                return Err(ReviewReason::Conflict);
            }
        }
    }
    Ok(first)
}
