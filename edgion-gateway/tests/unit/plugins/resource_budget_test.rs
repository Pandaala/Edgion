use super::*;
use std::time::Duration;

tokio::task_local! {
    pub(crate) static TEST_BUDGET: &'static PluginBudget;
}

pub(crate) fn process() -> &'static PluginBudget {
    TEST_BUDGET
        .try_with(|budget| *budget)
        .unwrap_or_else(|_| shared_process())
}

impl PluginBudget {
    pub(crate) fn used(&self, kind: Kind) -> u64 {
        self.counter(kind).used()
    }
}

fn budget() -> PluginBudget {
    ResourceBudgetConfig {
        plugin_memory_limit: "154MiB".into(),
        limits: PluginLimits {
            grpc_json_transcoder: Some("90MiB".into()),
            graphql: Some("96MiB".into()),
        },
    }
    .resolve()
    .unwrap()
}

#[test]
fn validates_limits_and_publishes_one_budget() {
    for invalid in ["0", "121MiB", "bogus", "1e30"] {
        assert!(ResourceBudgetConfig {
            plugin_memory_limit: invalid.into(),
            ..Default::default()
        }
        .resolve()
        .is_err());
    }
    for (grpc, graphql) in [
        ("57MiB", "96MiB"),
        ("58MiB", "95MiB"),
        ("513MiB", "96MiB"),
        ("64MiB", "513MiB"),
    ] {
        assert!(ResourceBudgetConfig {
            limits: PluginLimits {
                grpc_json_transcoder: Some(grpc.into()),
                graphql: Some(graphql.into())
            },
            ..Default::default()
        }
        .resolve()
        .is_err());
    }
    let old = process();
    assert!(initialize(&ResourceBudgetConfig::default()).is_err());
    assert!(std::ptr::eq(old, process()));
}

#[test]
fn category_and_total_refusals_rollback_and_shrink_returns_credit() {
    let budget = budget();
    let mut a = budget.try_reserve(Kind::Grpc, GRPC_PEAK).unwrap();
    let b = budget.try_reserve(Kind::Grpc, GRPC_PEAK).unwrap();
    assert!(budget.try_reserve(Kind::Grpc, 1).is_none());
    assert!(budget.try_reserve(Kind::Graphql, GRAPHQL_EVALUATION).is_none());
    assert_eq!(budget.used(Kind::Graphql), 0);
    drop(b);
    let gql = budget.try_reserve(Kind::Graphql, GRAPHQL_EVALUATION).unwrap();
    assert!(budget.try_reserve(Kind::Grpc, 1).is_none());
    a.shrink_to(GRPC_RETAINED);
    assert_eq!(budget.used(Kind::Grpc), GRPC_RETAINED);
    let scratch = budget.try_reserve(Kind::Grpc, RESPONSE_WORKSPACE).unwrap();
    assert_eq!(budget.total.used(), 128 * MIB);
    drop((scratch, a, gql));
    assert_eq!(budget.total.used(), 0);
}

#[tokio::test]
async fn response_progress_under_full_load_is_deadline_and_cancellation_bounded() {
    let budget = budget();
    let deadline = Instant::now() + Duration::from_secs(10);
    let protected = budget.response_workspace(deadline).await.unwrap();
    let extra = budget.response_workspace(deadline).await.unwrap();
    assert_eq!(budget.used(Kind::Grpc), RESPONSE_WORKSPACE);
    drop(extra);
    let _grpc = budget.try_reserve(Kind::Grpc, GRPC_PEAK).unwrap();
    let _graphql = budget.try_reserve(Kind::Graphql, GRAPHQL_EVALUATION).unwrap();
    assert!(budget
        .response_workspace(Instant::now() + Duration::from_millis(5))
        .await
        .is_none());
    {
        let mut waiter = Box::pin(budget.response_workspace(deadline));
        assert!(futures::poll!(&mut waiter).is_pending());
    }
    let mut next = Box::pin(budget.response_workspace(deadline));
    assert!(futures::poll!(&mut next).is_pending());
    drop(protected);
    assert!(next.await.is_some());
    assert!(budget.response_workspace(Instant::now()).await.is_none());
    assert_eq!(budget.total.used(), 128 * MIB);
}

#[test]
fn concurrent_classes_cannot_overdraw_the_process_capacity() {
    let budget = budget();
    let barrier = std::sync::Barrier::new(16);
    std::thread::scope(|scope| {
        for i in 0..16 {
            let budget = &budget;
            let barrier = &barrier;
            scope.spawn(move || {
                let kind = if i % 2 == 0 { Kind::Graphql } else { Kind::Grpc };
                let _lease = budget.try_reserve(kind, 16 * MIB);
                barrier.wait();
                assert_eq!(budget.total.used(), 128 * MIB);
                assert!(budget.used(Kind::Grpc) <= 64 * MIB);
                assert!(budget.used(Kind::Graphql) <= 96 * MIB);
                barrier.wait();
            });
        }
    });
    assert_eq!(budget.total.used(), 0);
}
