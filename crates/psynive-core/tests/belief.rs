use super::*;

#[test]
fn diversity_and_contestation_include_their_boundaries() {
    let policy = Policy::default();
    let boundary = EvidenceTotals {
        traces: 3,
        sessions: 3,
        span_hours: 24.0,
        weight: 1.5,
    };
    assert_eq!(policy.backing_units(&boundary), 1);
    for totals in [
        EvidenceTotals {
            sessions: 2,
            ..boundary
        },
        EvidenceTotals {
            span_hours: 23.999,
            ..boundary
        },
        EvidenceTotals {
            weight: 1.499,
            ..boundary
        },
        EvidenceTotals::default(),
    ] {
        assert_eq!(policy.backing_units(&totals), 0);
    }
    let mut evidence = BeliefEvidence {
        support: EvidenceTotals {
            traces: 6,
            weight: 3.0,
            ..boundary
        },
        counter: boundary,
    };
    assert_eq!(policy.status(false, &evidence), BeliefStatus::Contested);
    evidence.support.weight = 3.001;
    assert_eq!(policy.status(false, &evidence), BeliefStatus::Active);
    evidence.support = EvidenceTotals::default();
    assert_eq!(policy.status(false, &evidence), BeliefStatus::Hypothesis);
    assert_eq!(policy.status(true, &evidence), BeliefStatus::Contested);
}
