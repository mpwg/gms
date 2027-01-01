// SPDX-License-Identifier: AGPL-3.0-or-later

//! GMS #50. Synthetic catalog IDs after independent candidate lookups.

use gms_arr::identify::{Change, Decision, Evidence, Hint, ReviewReason, decide};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct MovieId(u32);

const A: MovieId = MovieId(17);
const B: MovieId = MovieId(42);

fn hint(evidence: Evidence, candidate: MovieId) -> Hint<MovieId> {
    Hint {
        evidence,
        candidate,
    }
}

#[test]
fn t1_explicit_id_selects_the_right_release_on_repeated_scans() {
    // Both releases are called "Harbor". The filename suggests the 1992
    // release A, but the explicit identifier names the 2026 release B.
    let hints = [hint(Evidence::TitleYear, A), hint(Evidence::ExplicitId, B)];
    for (previous, change) in [(None, Change::New), (Some(B), Change::Unchanged)] {
        assert_eq!(
            decide(previous, &hints),
            Decision::Assign {
                candidate: B,
                evidence: Evidence::ExplicitId,
                change,
            }
        );
    }
}

#[test]
fn t2_equal_title_and_year_need_confirmation_of_a_listed_candidate() {
    let first = hint(Evidence::TitleYear, A);
    let second = hint(Evidence::TitleYear, B);
    for pair in [[first, second], [second, first]] {
        assert_eq!(
            decide(None, &[pair[0], pair[1], first]),
            Decision::Review {
                reason: ReviewReason::Ambiguous,
                hints: vec![first, second],
            }
        );
        let confirmed = [pair[0], pair[1], hint(Evidence::Manual, B)];
        assert_eq!(
            decide(None, &confirmed),
            Decision::Assign {
                candidate: B,
                evidence: Evidence::Manual,
                change: Change::New,
            }
        );
    }
}

#[test]
fn t3_a_service_can_replace_the_file_link_without_transferring_the_previous_identity() {
    let hints = [
        hint(Evidence::Plex, A),
        hint(Evidence::Manual, A),
        hint(Evidence::ExplicitId, A),
        hint(Evidence::Managed, B),
    ];
    assert_eq!(
        decide(Some(A), &hints),
        Decision::Assign {
            candidate: B,
            evidence: Evidence::Managed,
            change: Change::Reassigned,
        }
    );
    // Two services proposing different targets must not transfer the link.
    let mut conflicting = hints.to_vec();
    conflicting.push(hint(Evidence::Managed, A));
    assert!(matches!(
        decide(Some(A), &conflicting),
        Decision::Review {
            reason: ReviewReason::Ambiguous,
            ..
        }
    ));
}

#[test]
fn corroborating_sources_choose_the_strongest_evidence_in_any_order() {
    let order = [
        Evidence::TitleYear,
        Evidence::Plex,
        Evidence::Nfo,
        Evidence::ExplicitId,
    ];
    let mut hints = Vec::new();
    for evidence in order {
        hints.extend([hint(evidence, B); 2]);
        let expected = Decision::Assign {
            candidate: B,
            evidence,
            change: Change::New,
        };
        assert_eq!(decide(None, &hints), expected);
        hints.reverse();
        assert_eq!(decide(None, &hints), expected);
    }
}

#[test]
fn inconsistent_strong_evidence_requires_review_even_with_a_majority() {
    let explicit = hint(Evidence::ExplicitId, A);
    let metadata = hint(Evidence::Nfo, A);
    let plex = hint(Evidence::Plex, B);
    assert_eq!(
        decide(None, &[metadata, plex, explicit, metadata]),
        Decision::Review {
            reason: ReviewReason::Conflict,
            hints: vec![explicit, metadata, plex],
        }
    );
    let confirm = hint(Evidence::Manual, B);
    assert_eq!(
        decide(Some(A), &[metadata, plex, explicit, confirm]),
        Decision::Assign {
            candidate: B,
            evidence: Evidence::Manual,
            change: Change::Reassigned
        }
    );
}

#[test]
fn a_stale_manual_confirmation_cannot_introduce_a_new_candidate() {
    let old = hint(Evidence::Manual, A);
    let current = hint(Evidence::ExplicitId, B);
    assert_eq!(
        decide(None, &[current, old]),
        Decision::Review {
            reason: ReviewReason::Conflict,
            hints: vec![old, current]
        }
    );
}

#[test]
fn previous_link_alone_neither_confirms_the_target_nor_authorizes_a_change() {
    assert_eq!(
        decide(Some(A), &[]),
        Decision::Review {
            reason: ReviewReason::Missing,
            hints: vec![]
        }
    );
    for evidence in [
        Evidence::ExplicitId,
        Evidence::Nfo,
        Evidence::Plex,
        Evidence::TitleYear,
    ] {
        let proposed = hint(evidence, B);
        assert_eq!(
            decide(Some(A), &[proposed]),
            Decision::Review {
                reason: ReviewReason::Conflict,
                hints: vec![proposed]
            }
        );
    }
}
