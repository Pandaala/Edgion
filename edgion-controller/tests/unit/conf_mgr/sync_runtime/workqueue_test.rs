//! Unit tests for `workqueue.rs` (see `super`).
use super::*;

#[tokio::test]
async fn delayed_duplicates_keep_first_chain_and_ready_wins_depth_ties() {
    let queue = Workqueue::with_defaults("test");
    let key = "ns/key".to_string();
    let first = TriggerChain::new().extend("Gateway", "ns/first");
    let other = TriggerChain::new().extend("Gateway", "ns/other");
    assert!(
        queue
            .enqueue_after(key.clone(), Duration::from_millis(20), first.clone())
            .await
    );
    // A duplicate timer cannot replace the original even with a deeper chain.
    assert!(
        !queue
            .enqueue_after(key.clone(), Duration::ZERO, other.extend("Gateway", "ns/third"))
            .await
    );
    let item = tokio::time::timeout(Duration::from_secs(2), queue.dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.trigger_chain.depth(), 1);
    assert_eq!(item.trigger_chain.sources[0].key, "ns/first");

    // Leave the first promotion ready until the second collides with it.
    for chain in [first, other] {
        assert!(queue.enqueue_after(key.clone(), Duration::ZERO, chain).await);
        tokio::time::timeout(Duration::from_secs(2), async {
            while queue.depths().2 != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(queue.depths(), (1, 1, 0));
    }
    let item = queue.dequeue().await.unwrap();
    assert_eq!(item.trigger_chain.sources[0].key, "ns/first");
    assert_eq!(queue.depths(), (0, 0, 0));
}

#[tokio::test]
async fn test_workqueue_lifecycle_scenarios() {
    // scenario: baseline enqueue + dequeue
    {
        let queue = Workqueue::with_defaults("test");

        assert!(queue.enqueue("ns/name".to_string()).await);
        assert_eq!(queue.len(), 1);

        let item = queue.dequeue().await.unwrap();
        assert_eq!(item.key, "ns/name");
        assert!(item.trigger_chain.sources.is_empty());
        assert_eq!(queue.len(), 0);

        queue.done(&item.key);
    }

    // scenario: dedup — second enqueue of same key returns false
    {
        let queue = Workqueue::with_defaults("test");

        assert!(queue.enqueue("ns/name".to_string()).await);
        assert!(!queue.enqueue("ns/name".to_string()).await);
        assert_eq!(queue.len(), 1);
    }

    // scenario: re-enqueue while item is in-flight (after dequeue, before done)
    {
        // lifecycle phase: item dequeued but not yet done — key removed from pending,
        // so a new enqueue of the same key must succeed
        let queue = Workqueue::with_defaults("test");

        queue.enqueue("ns/name".to_string()).await;
        let _item = queue.dequeue().await.unwrap();

        assert!(queue.enqueue("ns/name".to_string()).await);
        assert_eq!(queue.len(), 1);
    }

    // scenario: done releases the slot for re-enqueue
    {
        let queue = Workqueue::with_defaults("test");

        queue.enqueue("ns/name".to_string()).await;
        let item = queue.dequeue().await.unwrap();
        queue.done(&item.key);

        assert!(queue.enqueue("ns/name".to_string()).await);
    }

    // scenario: dirty requeue — re-enqueue lands while in-flight, second dequeue returns same key
    {
        // lifecycle phase: item is in-flight (dequeued, not yet done) when the same key
        // is re-enqueued; done() must promote the dirty entry so the next dequeue sees it
        let queue = Workqueue::with_defaults("test");

        queue.enqueue("ns/resource".to_string()).await;

        let item = queue.dequeue().await.unwrap();
        assert_eq!(item.key, "ns/resource");

        assert!(queue.enqueue("ns/resource".to_string()).await);

        queue.done(&item.key);

        assert_eq!(queue.len(), 1);

        let item2 = queue.dequeue().await.unwrap();
        assert_eq!(item2.key, "ns/resource");
        queue.done(&item2.key);

        assert_eq!(queue.len(), 0);
    }
}

#[tokio::test]
async fn test_metrics() {
    let queue = Workqueue::with_defaults("test");

    assert_eq!(queue.metrics().get_adds_total(), 0);
    assert_eq!(queue.metrics().get_depth(), 0);

    queue.enqueue("ns/name1".to_string()).await;
    queue.enqueue("ns/name2".to_string()).await;

    assert_eq!(queue.metrics().get_adds_total(), 2);
    assert_eq!(queue.metrics().get_depth(), 2);

    let item = queue.dequeue().await.unwrap();
    assert_eq!(queue.metrics().get_depth(), 1);

    queue.done(&item.key);
    assert_eq!(queue.metrics().get_depth(), 1);
}

#[tokio::test]
async fn test_concurrent_enqueue_dedup() {
    let queue = Arc::new(Workqueue::with_defaults("test"));
    let num_tasks = 20;
    let mut handles = vec![];

    for _ in 0..num_tasks {
        let q = queue.clone();
        let handle = tokio::spawn(async move { q.enqueue("ns/hotkey".to_string()).await });
        handles.push(handle);
    }

    let mut success_count = 0usize;
    for handle in handles {
        if handle.await.unwrap() {
            success_count += 1;
        }
    }
    assert_eq!(success_count, 1, "Exactly one enqueue should win the race");

    assert_eq!(
        queue.len(),
        1,
        "Queue should contain exactly one item after concurrent enqueues"
    );
    assert_eq!(queue.metrics().get_depth(), 1, "Metrics depth should be 1");
    assert_eq!(queue.metrics().get_adds_total(), 1, "Only 1 add should be counted");

    let item = queue.dequeue().await.unwrap();
    assert_eq!(item.key, "ns/hotkey");
    assert_eq!(queue.len(), 0);
    assert_eq!(queue.metrics().get_depth(), 0);
}

#[tokio::test]
async fn test_concurrent_enqueue_after_and_enqueue() {
    let queue = Arc::new(Workqueue::with_defaults("test"));
    let queue_clone1 = queue.clone();
    let queue_clone2 = queue.clone();

    // Concurrently call enqueue_after (with 100ms delay) and enqueue (immediate)
    // on the same key. This tests that:
    // 1. Both calls succeed in queueing the key (once in scheduled, once in pending)
    // 2. When we dequeue the immediate item, the pending is clear
    // 3. When the delay fires, it will add the key to pending again (since pending is empty)
    let enqueue_after_handle = tokio::spawn(async move {
        queue_clone1
            .enqueue_after("ns/key".to_string(), Duration::from_millis(100), TriggerChain::new())
            .await
    });

    let enqueue_handle = tokio::spawn(async move { queue_clone2.enqueue("ns/key".to_string()).await });

    let scheduled = enqueue_after_handle.await.unwrap();
    let enqueued = enqueue_handle.await.unwrap();

    // Both succeed independently — enqueue writes to pending, enqueue_after writes to scheduled.
    // Stage membership is independent, with one shared key in the backlog.
    assert!(enqueued, "immediate enqueue should succeed");
    assert!(scheduled, "enqueue_after should succeed");

    assert_eq!(queue.depths(), (1, 1, 1));

    // Dequeue the immediate item from the successful enqueue path
    let item = queue.dequeue().await.expect("Should have an item");
    assert_eq!(item.key, "ns/key");

    assert!(queue.is_empty());
    assert_eq!(queue.depths(), (1, 0, 1));

    // Now pending is empty. Wait for the delay to fire.
    sleep(Duration::from_millis(150)).await;

    // The delay loop will attempt to promote the scheduled item.
    // Since pending is now empty (we dequeued it above), the pending.insert succeeds
    // and the delayed item is promoted to the ready queue.
    let item2 = tokio::time::timeout(Duration::from_millis(500), queue.dequeue())
        .await
        .expect("Timeout waiting for delayed item")
        .expect("Queue should not be closed");
    assert_eq!(item2.key, "ns/key", "Delayed item should be the same key");

    // Now all should be processed
    assert_eq!(queue.len(), 0, "Pending queue should be empty after draining");
    assert_eq!(queue.backlog(), 0);
}

#[tokio::test]
async fn test_delay_fire_collision_preserves_chain() {
    // When enqueue_after's delay fires and the key is already pending from a
    // concurrent immediate enqueue, the trigger chain must be merged into the
    // pending entry, not silently dropped. Otherwise the cycle detector loses
    // cascade history and `max_trigger_cycles` cannot fire.
    let queue = Workqueue::with_defaults("test");
    let chain = TriggerChain::new().extend("HTTPRoute", "default/route-x");
    assert_eq!(chain.depth(), 1);

    // Schedule with delay (50ms) carrying a chain of depth 1.
    queue
        .enqueue_after("ns/key".to_string(), Duration::from_millis(50), chain.clone())
        .await;

    // Immediate enqueue lands in pending with empty chain. The delayed item is
    // still parked in the heap; when its 50ms timer fires it will hit the
    // pending-collision branch.
    queue.enqueue("ns/key".to_string()).await;

    // Wait for the delay to fire while the immediate item is still pending
    // (we deliberately do NOT dequeue between the two enqueues).
    sleep(Duration::from_millis(120)).await;

    assert_eq!(queue.depths(), (1, 1, 0));
    // Dequeue: the surviving WorkItem must carry the merged chain (depth 1),
    // not the empty chain that would result if the collision dropped the chain.
    let item = queue.dequeue().await.expect("Should have an item");
    assert_eq!(item.key, "ns/key");
    assert_eq!(
        item.trigger_chain.depth(),
        1,
        "Chain must be preserved when delay-fire collides with pending"
    );
    assert_eq!(item.trigger_chain.sources[0].kind, "HTTPRoute");
    assert_eq!(item.trigger_chain.sources[0].key, "default/route-x");

    assert_eq!(queue.len(), 0, "No more items after dequeue");
}

#[tokio::test]
async fn cancelling_admission_at_a_budget_yield_leaves_no_queued_key() {
    let queue = Workqueue::with_defaults("HTTPRoute");
    tokio::spawn(async move {
        while tokio::task::coop::has_budget_remaining() {
            tokio::task::consume_budget().await;
        }
        assert!(futures::poll!(Box::pin(queue.enqueue("ready".into()))).is_pending());
        assert!(futures::poll!(Box::pin(queue.enqueue_after(
            "delayed".into(),
            Duration::ZERO,
            TriggerChain::new()
        )))
        .is_pending());
        assert_eq!(queue.depths(), (0, 0, 0));
        assert!(queue.is_empty());
        assert!(queue.enqueue("ready".into()).await);
        assert!(
            queue
                .enqueue_after("delayed".into(), Duration::ZERO, TriggerChain::new())
                .await
        );
        assert_eq!(queue.backlog(), 2);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn producers_make_progress_before_the_worker_can_drain() {
    let queue = Workqueue::with_defaults("HTTPRoute");
    const COUNT: usize = 5100;
    tokio::time::timeout(Duration::from_secs(5), async {
        for index in 0..COUNT {
            assert!(queue.enqueue(format!("ready-{index}")).await);
            assert!(
                queue
                    .enqueue_after(format!("delayed-{index}"), Duration::ZERO, TriggerChain::new())
                    .await
            );
        }
        assert_eq!(queue.backlog(), COUNT * 2);
        let mut received = std::collections::HashSet::new();
        for _ in 0..COUNT * 2 {
            let item = queue.dequeue().await.unwrap();
            assert!(received.insert(item.key));
        }
        assert_eq!(queue.depths(), (0, 0, 0));
        assert!(queue.is_empty());
    })
    .await
    .expect("publishing and draining every distinct key should complete");
}

#[tokio::test]
async fn closed_ready_channel_rolls_back_only_ready_membership() {
    let queue = Workqueue::with_defaults("HTTPRoute");
    queue.rx.lock().await.close();
    assert!(!queue.enqueue("new".into()).await);
    assert_eq!(queue.backlog(), 0);
    assert!(
        queue
            .enqueue_after("scheduled".into(), Duration::from_secs(60), TriggerChain::new())
            .await
    );
    assert!(!queue.enqueue("scheduled".into()).await);
    assert_eq!(queue.backlog(), 1);
    assert!(queue.is_empty());
}

impl WorkqueueMetrics {
    pub fn get_adds_total(&self) -> u64 {
        self.adds_total.load(Ordering::Relaxed)
    }
}

impl Workqueue {
    pub fn metrics(&self) -> Arc<WorkqueueMetrics> {
        self.ready.metrics.clone()
    }
}
