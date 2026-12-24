use super::*;
use std::cell::Cell;
use std::future::{pending, ready};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Guard(CancellationToken);

#[async_trait::async_trait]
impl AcmeOperationGuard for Guard {
    async fn check(&self, _: &'static str) -> Result<()> {
        ensure!(!self.0.is_cancelled(), "retired");
        Ok(())
    }

    async fn cancelled(&self) {
        self.0.cancelled().await;
    }
}

fn challenge(domain: &str) -> ActiveHttpChallenge {
    ActiveHttpChallenge {
        domain: domain.into(),
        token: "example-token_1".into(),
        key_authorization: "example-token_1.expected".into(),
        expire_at: u64::MAX,
    }
}

fn response(status: u16, body: &'static str) -> Response {
    http::Response::builder().status(status).body(body).unwrap().into()
}

#[test]
fn only_requested_dns_hosts_and_single_token_segments_are_probed() {
    let domains = ["Example.COM".to_owned()];
    let mut c = challenge("example.com");
    assert_eq!(
        challenge_url(&domains, &c).unwrap().as_str(),
        "http://example.com/.well-known/acme-challenge/example-token_1"
    );
    assert!(challenge_url(&["other.com".into()], &c).is_err());
    for domain in [
        "127.0.0.1",
        "127.1",
        "[::1]",
        "example.com:80",
        "example.com/path",
        "a@b.com",
        "*.example.com",
    ] {
        assert!(challenge_url(&[domain.into()], &challenge(domain)).is_err());
    }
    for token in ["", "secret/other", "secret?query", "..", "secret%2Fpath"] {
        c.token = token.into();
        let error = challenge_url(&domains, &c).unwrap_err();
        assert!(!format!("{error:#}").contains("secret"));
    }
}

#[tokio::test]
async fn requires_exact_complete_body_and_http_200() {
    for (status, body) in [
        (301, "abc"),
        (204, "abc"),
        (404, "abc"),
        (200, "ab"),
        (200, "abc\n"),
        (200, "bad"),
    ] {
        assert!(!matches_response(response(status, body), b"abc").await);
    }
    for (tail, matches) in [("c", true), ("cdef", false)] {
        let chunks = stream::iter([Ok::<_, std::io::Error>("ab"), Ok(tail)]);
        let response = http::Response::new(reqwest::Body::wrap_stream(chunks)).into();
        assert_eq!(matches_response(response, b"abc").await, matches);
    }
}

#[tokio::test(start_paused = true)]
async fn one_delayed_domain_resets_the_whole_order_streak() {
    let domains = ["a.example.com".into(), "b.example.com".into()];
    let mut challenges = [challenge("a.example.com"), challenge("b.example.com")];
    challenges[1].key_authorization = "second".into();
    let rounds = Cell::new(0);
    let start = Instant::now();
    self_check(&Guard::default(), &domains, &challenges, |url| {
        if url.domain() == Some("b.example.com") {
            rounds.set(rounds.get() + 1);
            ready(match rounds.get() {
                1 => None,
                3 => Some(response(200, "stale")),
                _ => Some(response(200, "second")),
            })
        } else {
            ready(Some(response(200, "example-token_1.expected")))
        }
    })
    .await
    .unwrap();
    assert_eq!(rounds.get(), 6);
    assert_eq!(start.elapsed(), Duration::from_secs(10));
}

#[tokio::test(start_paused = true)]
async fn authority_recovery_retains_order_without_resetting_http_budget() {
    struct RecoveringGuard(std::sync::atomic::AtomicBool);

    #[async_trait::async_trait]
    impl AcmeOperationGuard for RecoveringGuard {
        async fn check(&self, _: &'static str) -> Result<()> {
            if self.0.swap(false, std::sync::atomic::Ordering::Relaxed) {
                sleep(CHECK_TIMEOUT + Duration::from_secs(1)).await;
            }
            Ok(())
        }
        async fn cancelled(&self) {
            pending().await
        }
    }

    for succeeds in [true, false] {
        let start = Instant::now();
        let guard = RecoveringGuard(true.into());
        let result = self_check(&guard, &["example.com".into()], &[challenge("example.com")], |_| {
            ready(succeeds.then(|| response(200, "example-token_1.expected")))
        })
        .await;
        assert_eq!(result.is_ok(), succeeds);
        let probing = if succeeds { CHECK_INTERVAL * 2 } else { CHECK_TIMEOUT };
        assert_eq!(start.elapsed(), CHECK_TIMEOUT + Duration::from_secs(1) + probing);
    }
}

#[tokio::test(start_paused = true)]
async fn a_stalled_exchange_cannot_outlive_the_order_budget() {
    let start = Instant::now();
    let err = self_check(
        &Guard::default(),
        &["example.com".into()],
        &[challenge("example.com")],
        |_| pending(),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("timed out"));
    assert_eq!(start.elapsed(), CHECK_TIMEOUT);
    assert!(!format!("{err:#}").contains("example-token"));
}

#[tokio::test(start_paused = true)]
async fn explicit_wait_bypasses_probes_and_observes_cancellation_and_expiry() {
    let mut spec: EdgionAcmeSpec = serde_json::from_value(serde_json::json!({
        "email":"admin@example.com", "privateKeySecretRef":{"name":"account"},
        "domains":["example.com"], "challenge":{"type":"http-01", "gatewayRef":{"name":"gw"}},
        "storage":{"secretName":"cert"}
    }))
    .unwrap();
    let attempt = Guard::default();
    let mut guard = ChallengeGuard {
        attempt: &attempt,
        expire_at: u64::MAX,
    };
    // An invalid target would fail before any network request in self-check mode.
    let challenges = [challenge("other.example.com")];
    for seconds in [0, 10] {
        let edgion_resources::resources::edgion_acme::AcmeChallenge::Http01 {
            wait_instead_of_self_check,
            ..
        } = &mut spec.challenge;
        *wait_instead_of_self_check = Some(format!("{seconds}s"));
        let start = Instant::now();
        wait_for_readiness(&guard, &spec, &challenges).await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(seconds));
    }
    guard.expire_at = 0;
    assert!(guard
        .check("activate")
        .await
        .unwrap_err()
        .to_string()
        .contains("expired"));
    let start = Instant::now();
    let (result, ()) = tokio::join!(wait_for_readiness(&guard, &spec, &challenges), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        attempt.0.cancel();
    });
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    assert_eq!(start.elapsed(), Duration::from_secs(1));
    assert_eq!(guard.check("activate").await.unwrap_err().to_string(), "retired");
}
