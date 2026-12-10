use super::*;
use BudgetDimension::{ContextTokens, Cost, ModelCalls, WallClock};

#[test]
fn incomplete_dimensions_follow_budget_order_even_at_the_exact_threshold() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let scope = ResourceScope::task("partial");
    let mut first = sample(scope.clone(), 1, 6);
    first.wall_clock_ms = 2;
    first.cost_micros = 10;
    meter.record(&first).unwrap();
    meter.record(&sample(scope.clone(), 1, 0)).unwrap();

    for (limits, dimension) in [
        (budget(2, 6, 10, 2), ContextTokens),
        (budget(2, 0, 10, 2), WallClock),
        (budget(2, 0, 10, 0), Cost),
    ] {
        assert_eq!(
            meter.check(&scope, &limits).unwrap(),
            BudgetVerdict::Incomplete {
                dimension,
                reported_samples: 1,
                samples: 2
            }
        );
    }
    assert_eq!(
        meter.check(&scope, &budget(2, 0, 0, 0)).unwrap(),
        BudgetVerdict::Within {
            remaining: BudgetRemaining {
                model_calls: Some(0),
                context_tokens: None,
                wall_clock_ms: None,
                cost_micros: None
            }
        }
    );
}

#[test]
fn a_known_overspend_precedes_incomplete_dimensions_and_keeps_the_existing_order() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let scope = ResourceScope::service("partial");
    let mut first = sample(scope.clone(), 3, 10);
    first.wall_clock_ms = 7;
    first.cost_micros = 12;
    meter.record(&first).unwrap();
    meter.record(&ResourceSample::new(scope.clone())).unwrap();

    for (limits, dimension, limit, used) in [
        (budget(2, 9, 11, 6), ContextTokens, 9, 10),
        (budget(2, 10, 11, 6), ModelCalls, 2, 3),
        (budget(3, 10, 11, 6), WallClock, 6, 7),
        (budget(3, 10, 11, 7), Cost, 11, 12),
    ] {
        assert_eq!(
            meter.check(&scope, &limits).unwrap(),
            BudgetVerdict::Exceeded {
                dimension,
                limit,
                used
            }
        );
    }
}

#[test]
fn no_samples_and_explicit_zero_preserve_the_full_budget_but_a_missing_value_does_not() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let scope = ResourceScope::task("zero");
    let limits = budget(1, 2, 3, 4);
    let full = BudgetVerdict::Within {
        remaining: BudgetRemaining {
            model_calls: Some(1),
            context_tokens: Some(2),
            cost_micros: Some(3),
            wall_clock_ms: Some(4),
        },
    };
    assert_eq!(meter.check(&scope, &limits).unwrap(), full);
    let zero = ResourceSample::new(scope.clone());
    meter
        .record_observed(
            &zero,
            ResourceObservations {
                context_tokens: true,
                wall_clock_ms: true,
                cost_micros: true,
            },
        )
        .unwrap();
    assert_eq!(meter.check(&scope, &limits).unwrap(), full);
    meter.record(&zero).unwrap();
    assert_eq!(
        meter.check(&scope, &limits).unwrap(),
        BudgetVerdict::Incomplete {
            dimension: ContextTokens,
            reported_samples: 1,
            samples: 2
        }
    );
    assert_eq!(
        meter.check(&scope, &budget(0, 0, 0, 0)).unwrap(),
        BudgetVerdict::Within {
            remaining: BudgetRemaining {
                model_calls: None,
                context_tokens: None,
                cost_micros: None,
                wall_clock_ms: None
            }
        }
    );
}

#[test]
fn v1_samples_keep_their_known_totals_and_their_unknown_measurement_coverage() {
    let store = store();
    let schemas = schemas();
    let meter = ResourceMeter::new(&store, &schemas, &Time);
    let scope = ResourceScope::runtime_task("legacy-runtime", 7);
    let artifact = coverage::legacy_artifact(&meter, &scope);
    store.append_current_resolved(&artifact, &schemas).unwrap();
    for (limits, dimension) in [
        (budget(1, 23, 10, 10), ContextTokens),
        (budget(1, 0, 10, 10), WallClock),
        (budget(1, 0, 10, 0), Cost),
    ] {
        assert_eq!(
            meter.check(&scope, &limits).unwrap(),
            BudgetVerdict::Incomplete {
                dimension,
                reported_samples: 0,
                samples: 1
            }
        );
    }
    assert_eq!(
        meter.check(&scope, &budget(1, 23, 9, 0)).unwrap(),
        BudgetVerdict::Exceeded {
            dimension: Cost,
            limit: 9,
            used: 10
        }
    );
}
