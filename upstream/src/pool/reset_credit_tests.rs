use super::*;
use crate::pool::state::{AccountQuota, QuotaResetCredits, QuotaSnapshot};
use crate::pool::testing::{
    FakeResponse, FakeServer, device_account, fake_jwt, test_app_with, write_test_codex_auth_tokens,
};
use crate::pool::time::hours;
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let data: Value =
        serde_json::from_str(include_str!("../../testdata/codex-upstream-failures.json"))
            .unwrap_or_else(|error| panic!("{error}"));
    data["assumptions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| entry["name"] == name)
        .unwrap_or_else(|| panic!("missing fixture {name}"))["payload"]
        .clone()
}

#[test]
fn expiring_reset_requires_a_named_available_credit_strictly_before_expiry() {
    let now = Timestamp::from_unix(1_800_000_000);
    for (offset, id, status, expected) in [
        (1801, "credit-1", "available", false),
        (1800, "credit-1", "available", true),
        (1, "credit-1", "available", true),
        (0, "credit-1", "available", false),
        (-1, "credit-1", "available", false),
        (20, " ", "available", false),
        (20, "credit-1", "redeemed", false),
    ] {
        let mut listing = fixture("reset credit details listing");
        let entry = &mut listing["credits"][0];
        entry["expires_at"] = now
            .add(crate::pool::time::seconds(offset))
            .to_string()
            .into();
        entry["id"] = id.into();
        entry["status"] = status.into();
        let listing = serde_json::from_value(listing).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            first_available_credit(&listing, Some(now)).is_some(),
            expected,
            "{offset} {id} {status}"
        );
    }
}

#[test]
fn expiring_reset_and_manual_spend_share_one_attempt_per_identity() {
    let attempts = ResetCreditAttempts::default();
    let mut active = attempts
        .try_begin("member-a".into())
        .unwrap_or_else(|| panic!("first spend"));
    assert!(attempts.try_begin("member-a".into()).is_none());
    assert!(attempts.try_begin("member-b".into()).is_some());
    *active = Some(ResetCreditAttempt {
        redeem_request_id: "request-selected".into(),
        credit_id: "credit-1".into(),
        at: Timestamp::now(),
    });
    drop(active);
    let resumed = attempts
        .try_begin("member-a".into())
        .unwrap_or_else(|| panic!("retry"));
    assert_eq!(
        resumed.as_ref().map(|a| a.redeem_request_id.as_str()),
        Some("request-selected")
    );
}

#[tokio::test]
async fn expiring_reset_rechecks_the_listing_and_reuses_uncertain_spends_outside_routing() {
    let mut standby = device_account("standby", "test-member", 100);
    standby.in_pool = false;
    let now = Timestamp::now();
    let expiry = now.add(minutes(30));
    let mut listing = fixture("reset credit details listing");
    listing["credits"][0]["expires_at"] = now.add(hours(1)).to_string().into();
    let listing = Arc::new(Mutex::new(listing));
    let upstream_listing = listing.clone();
    let failure = fixture("reset credit upstream server failure");
    let success = fixture("reset credit named spend succeeded");
    let sends = std::sync::atomic::AtomicUsize::new(0);
    let server = FakeServer::start(move |request| {
        if request.path.ends_with("/rate-limit-reset-credits") {
            return FakeResponse::json(
                200,
                &upstream_listing
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .to_string(),
            );
        }
        if request.path.ends_with("/consume")
            && sends.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0
        {
            return FakeResponse::json(200, &success.to_string());
        }
        FakeResponse::json(500, failure.as_str().unwrap_or_default())
    })
    .await;
    let (app, _dir) = test_app_with(vec![standby], |settings| {
        settings.codex_base_url = format!("{}/backend-api", server.url);
        settings.auto_spend_expiring_resets = true;
    });
    write_test_codex_auth_tokens(
        &app,
        "standby",
        &fake_jwt(now.add(hours(2))),
        "<refresh-token>",
    );
    app.write().state.quotas_mut().insert(
        "standby".into(),
        QuotaSnapshot {
            quota: Some(AccountQuota {
                reset_credits: Some(QuotaResetCredits {
                    available_count: Some(2),
                    expires_at: Some(expiry.unix()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
    );

    let retries = HashMap::new();
    assert_eq!(
        app.next_expiring_reset(now.unix() - 2, &retries),
        (None, Duration::from_secs(2))
    );
    assert_eq!(
        app.next_expiring_reset(now.unix(), &retries).0.as_deref(),
        Some("standby")
    );
    assert!(app.next_expiring_reset(expiry.unix(), &retries).0.is_none());
    let stop = Cancel::default();
    assert!(!app.spend_expiring_reset("standby", &stop).await);
    assert_eq!(
        server.requests().len(),
        1,
        "stale cache should only trigger a fresh listing"
    );
    listing
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)["credits"][0]["expires_at"] =
        expiry.to_string().into();
    assert!(
        !app.spend_expiring_reset("standby", &stop).await,
        "upstream lost the first verdict"
    );
    assert!(
        app.spend_expiring_reset("standby", &stop).await,
        "named retry succeeds"
    );
    let requests = server.requests();
    let consumes: Vec<_> = requests
        .iter()
        .filter(|r| r.path.ends_with("/consume"))
        .collect();
    assert_eq!(consumes.len(), 2);
    assert_eq!(consumes[0].body, consumes[1].body);
    let body: Value =
        serde_json::from_slice(&consumes[0].body).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(body["credit_id"], "credit-1");
    assert!(
        body["redeem_request_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(
        requests.iter().any(|r| r.path.ends_with("/usage")),
        "refresh the quota after spending"
    );

    app.write().upstream_enabled = false;
    assert!(app.next_expiring_reset(now.unix(), &retries).0.is_none());
    assert!(!app.spend_expiring_reset("standby", &stop).await);
    app.write().upstream_enabled = true;
    app.write().config.accounts_mut()[0].enabled = false;
    assert!(app.next_expiring_reset(now.unix(), &retries).0.is_none());
    assert!(!app.spend_expiring_reset("standby", &stop).await);
    assert_eq!(server.requests().len(), requests.len());
}
