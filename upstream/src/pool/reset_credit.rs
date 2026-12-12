//! Spending a reset credit the way a native Codex spends one.
//!
//! A port of reset_credit.go and the quota/reset-credit account action. A
//! native Codex resets from its /usage picker (tui chatwidget/usage.rs and
//! reset_credits.rs, through app-server account_processor/rate_limit_resets.rs
//! and backend-client rate_limit_resets.rs): it lists the account's credits,
//! offers the available ones soonest-expiring first with the first selected,
//! and spends the chosen one by id under a fresh idempotency key. A failed
//! attempt's "Try again" resends the same key and the same credit, so a spend
//! that went through but lost its answer comes back already_redeemed instead
//! of spending a second credit. The pool once let upstream pick the credit and
//! minted a new key on every click: a credit about to expire could outlive the
//! reset meant to use it, and a retried click could spend twice.

use super::app::{App, Inner};
use super::http_io::Cancel;
use super::http_io::ResponseWriter;
use super::http_io::write_json;
use super::http_io::write_openai_error;
use super::metadata::CodexAuthInfo;
use super::own_call::OwnCall;
use super::state::Account;
use super::stream::MAX_REQUEST_BODY;
use super::stream::SseReader;
use super::time::Timestamp;
use super::time::minutes;
use http::StatusCode;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

/// app-server rate_limit_resets.rs RATE_LIMIT_RESET_DETAILS_REQUEST_TIMEOUT
/// and RATE_LIMIT_RESET_REQUEST_TIMEOUT.
const RESET_CREDIT_DETAILS_TIMEOUT: Duration = Duration::from_secs(5);
const RESET_CREDIT_CONSUME_TIMEOUT: Duration = Duration::from_secs(10);
const QUOTA_REFRESH_TIMEOUT: Duration = Duration::from_secs(30);
const EXPIRING_RESET_MINUTES: i64 = 30;
/// How long a failed attempt stays the one a retry resends. Codex keeps it
/// while its "Try again" prompt is open; the pool has no prompt, so it keeps
/// it for a while an operator would plausibly still be retrying.
const RESET_CREDIT_RETRY_WINDOW_MINUTES: i64 = 10;

/// A spend that failed without an upstream verdict. The credit id is
/// upstream's identifier: it lives in memory for the retry only, never in
/// runtime state, a log line or a response.
#[derive(Clone, Debug, Default)]
struct ResetCreditAttempt {
    pub redeem_request_id: String,
    pub credit_id: String,
    pub at: Timestamp,
}

type PendingSpend = Option<ResetCreditAttempt>;

/// Manual and scheduled spends share a single pending attempt per upstream
/// identity, including when the same login was added in two local slots.
#[derive(Default)]
pub struct ResetCreditAttempts {
    accounts: Mutex<HashMap<String, Arc<AsyncMutex<PendingSpend>>>>,
}

impl ResetCreditAttempts {
    fn try_begin(&self, identity: String) -> Option<OwnedMutexGuard<PendingSpend>> {
        let mut accounts = self
            .accounts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Timestamp::now();
        // Discard settled or abandoned entries, but keep every lock held by a
        // caller and every uncertain spend that a retry must still reuse.
        accounts.retain(|_, account| match account.try_lock() {
            Ok(pending) => pending.as_ref().is_some_and(|attempt| {
                now.sub(&attempt.at) <= minutes(RESET_CREDIT_RETRY_WINDOW_MINUTES)
            }),
            Err(_) => true,
        });
        let pending = accounts
            .entry(identity)
            .or_default()
            .clone()
            .try_lock_owned()
            .ok()?;
        Some(pending)
    }
}

/// backend-client types.rs RateLimitResetCreditDetails as far as the picker
/// reads it. The id is decoded only here, to spend the credit, and goes no
/// further than the consume request.
#[derive(Debug, Default, Deserialize)]
pub struct ResetCreditListing {
    #[serde(default)]
    pub available_count: i64,
    #[serde(default)]
    pub credits: Vec<ListedCredit>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ListedCredit {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub granted_at: String,
    #[serde(default)]
    pub expires_at: Option<String>,
}

/// Native picker order (tui reset_credits.rs reset_credit_options). App-server
/// rejects the whole listing on an invalid timestamp. For an automatic spend
/// also require a named credit inside its own final half hour.
fn first_available_credit(
    listing: &ResetCreditListing,
    spend_time: Option<Timestamp>,
) -> Option<&ListedCredit> {
    if listing.available_count <= 0 {
        return None;
    }
    let mut choices = Vec::new();
    for credit in &listing.credits {
        Timestamp::parse(&credit.granted_at).ok()?;
        let expires = credit
            .expires_at
            .as_deref()
            .map(Timestamp::parse)
            .transpose()
            .ok()?;
        if credit.status != "available" {
            continue;
        }
        if let Some(now) = spend_time
            && (credit.id.trim().is_empty()
                || !expires.is_some_and(|end| {
                    now < end && end <= now.add(minutes(EXPIRING_RESET_MINUTES))
                }))
        {
            continue;
        }
        // A credit with no expiry sorts last. Ties keep upstream's order.
        choices.push((expires.map_or(i64::MAX, |end| end.unix()), credit));
    }
    choices
        .into_iter()
        .min_by_key(|(end, _)| *end)
        .map(|(_, credit)| credit)
}

pub fn native_reset_credit_choice(listing: &ResetCreditListing) -> String {
    first_available_credit(listing, None)
        .map(|c| c.id.clone())
        .unwrap_or_default()
}

/// The picker's answer to no_credit for a named credit (tui
/// chatwidget/usage.rs finish_rate_limit_reset_consume).
pub fn reset_credit_no_longer_available(outcome: &str, credit_id: &str) -> bool {
    matches!(
        outcome.trim().to_ascii_lowercase().as_str(),
        "no_credit" | "nocredit" | "nocreditsavailable" | "nocredits"
    ) && !credit_id.is_empty()
}

fn reset_identity(inner: &Inner, item: &Account) -> String {
    let identity = inner.upstream_identity_key(item);
    if identity.is_empty() {
        format!("slot:{}", item.id)
    } else {
        identity
    }
}

impl App {
    /// The pinned app-server lists before spending (rate_limit_resets.rs).
    /// An unavailable listing permits the manual picker's unnamed fallback only.
    async fn list_reset_credits(
        &self,
        account_id: &str,
        auth: &CodexAuthInfo,
    ) -> Option<ResetCreditListing> {
        let call = OwnCall::ResetCredits(self.codex_backend_call(
            account_id,
            self.settings.codex_reset_credits_url(),
            auth,
        ));
        tokio::time::timeout(RESET_CREDIT_DETAILS_TIMEOUT, async {
            let response = self.send_own_call(&call).await.ok()?;
            if !response.status.is_success() {
                return None;
            }
            let body = SseReader::new(response.body)
                .read_all(MAX_REQUEST_BODY)
                .await
                .ok()?;
            serde_json::from_slice::<ResetCreditListing>(&body).ok()
        })
        .await
        .ok()
        .flatten()
    }

    async fn spend_reset_attempt(
        &self,
        account_id: &str,
        auth: &CodexAuthInfo,
        pending: &mut PendingSpend,
        credit_id: &str,
        deadline: tokio::time::Instant,
    ) -> Result<String, String> {
        // Store the attempt before sending so a cancelled task or a lost answer
        // leaves the same button/worker retry, as Codex's /usage "Try again".
        let attempt = pending.get_or_insert_with(|| ResetCreditAttempt {
            redeem_request_id: super::crypto::random_uuid(),
            credit_id: credit_id.to_owned(),
            at: Timestamp::now(),
        });
        attempt.at = Timestamp::now();
        let until = deadline.min(tokio::time::Instant::now() + RESET_CREDIT_CONSUME_TIMEOUT);
        let outcome = tokio::time::timeout_at(
            until,
            self.consume_codex_reset_credit(
                account_id,
                auth,
                &attempt.redeem_request_id,
                &attempt.credit_id,
            ),
        )
        .await
        .map_err(|_| "consume reset credit: context deadline exceeded".to_string())??;
        *pending = None;
        Ok(outcome)
    }

    /// The caller owns the idempotency key and the credit selection. The
    /// expiry worker always supplies a freshly verified, nonempty credit id.
    pub async fn consume_codex_reset_credit(
        &self,
        account_id: &str,
        auth: &CodexAuthInfo,
        redeem_request_id: &str,
        credit_id: &str,
    ) -> Result<String, String> {
        // Upstream reads this key as redeem_request_id and requires it; credit_id
        // names the credit Codex's picker selected and is left out only where
        // Codex leaves it out. Codex's own redemption (backend-client
        // rate_limit_resets.rs consume_rate_limit_reset_credit_request).
        let call = OwnCall::ConsumeResetCredit {
            backend: self.codex_backend_call(
                account_id,
                self.settings.codex_reset_credit_consume_url(),
                auth,
            ),
            redeem_request_id: redeem_request_id.to_string(),
            credit_id: Some(credit_id.to_string()).filter(|id| !id.is_empty()),
        };
        let response = self
            .send_own_call(&call)
            .await
            .map_err(|error| format!("consume reset credit: {error}"))?;
        let status = response.status;
        let payload = SseReader::new(response.body)
            .read_all(MAX_REQUEST_BODY)
            .await
            .map_err(|error| format!("read reset-credit consume response: {error}"))?;
        if !status.is_success() {
            // Report only the sanitized upstream code. The raw body may carry
            // account or token detail that must not reach the admin surface.
            // The log keeps upstream's own explanation, sanitized and bounded:
            // a bare status cannot say which part of the request upstream
            // refused.
            let detail = super::quota::upstream_error_detail(&payload);
            if !detail.is_empty() {
                self.logger.printf(&format!(
                    "reset credit consume rejected with status {}: {detail}",
                    status.as_u16()
                ));
            }
            let code = super::quota::extract_upstream_error_code(&payload);
            if !code.is_empty() {
                return Err(format!(
                    "upstream returned status {} [{code}]",
                    status.as_u16()
                ));
            }
            return Err(format!("upstream returned status {}", status.as_u16()));
        }
        // Upstream names its verdict "code". "outcome" is the Codex client's
        // own spelling for the same enum on its JSON-RPC surface, and reading
        // that name here would leave every verdict empty and unrecognized.
        #[derive(Deserialize)]
        struct Decoded {
            #[serde(default)]
            code: String,
        }
        let decoded: Decoded = serde_json::from_slice(&payload)
            .map_err(|error| format!("decode reset-credit consume response: {error}"))?;
        Ok(super::plan::clean_metadata_token(&decoded.code))
    }
}

impl App {
    /// Use the ordinary quota poll's cached expiry only to schedule a wake-up.
    /// List and consume with the pinned Codex backend-client rate_limit_resets.rs
    /// requests. A missing listing, changed expiry, or unnamed picker fallback
    /// can never authorize an automatic spend.
    async fn spend_expiring_reset(&self, id: &str, stop: &Cancel) -> bool {
        let eligible = |inner: &Inner, item: &Account| {
            item.enabled
                && super::plan::is_codex_device_auth(item)
                && !inner.pi_only(item)
                && inner.has_usable_auth(item)
        };
        let (item, identity) = {
            let inner = self.read();
            let Some(item) = inner.account(id) else {
                return false;
            };
            if !self.settings.auto_spend_expiring_resets
                || !inner.upstream_enabled
                || !eligible(&inner, item)
            {
                return false;
            }
            (item.clone(), reset_identity(&inner, item))
        };
        if self.credential_refused(&item) {
            return false;
        }
        let Some(mut pending) = self.reset_attempts.try_begin(identity.clone()) else {
            return false;
        };
        let deadline = tokio::time::Instant::now() + QUOTA_REFRESH_TIMEOUT;
        let Ok(Ok(auth)) =
            tokio::time::timeout_at(deadline, self.refreshed_codex_auth(&item)).await
        else {
            return false;
        };
        let Some(listing) = self.list_reset_credits(id, &auth).await else {
            return false;
        };
        {
            // An operator may disable, remove or re-sign the slot during the
            // list. Leaving routing alone is fine: the credit still expires.
            let inner = self.read();
            if !inner.upstream_enabled
                || !inner.account(id).is_some_and(|current| {
                    eligible(&inner, current) && reset_identity(&inner, current) == identity
                })
            {
                return false;
            }
        }
        if stop.is_cancelled() || self.credential_refused(&item) {
            return false;
        }
        let Some(credit) = first_available_credit(&listing, Some(Timestamp::now())) else {
            return false;
        };
        if pending
            .as_ref()
            .is_some_and(|attempt| attempt.credit_id != credit.id)
        {
            // A manual retry may be unnamed or refer to another credit. Never
            // replay it under the narrower expiry authorization.
            return false;
        }
        match self
            .spend_reset_attempt(id, &auth, &mut pending, &credit.id, deadline)
            .await
        {
            Ok(outcome) => {
                let (message, consumed) = super::quota::reset_credit_outcome_message(&outcome);
                self.logger
                    .printf(&format!("expiring reset credit: {message}"));
                if consumed {
                    // Count and windows may both have changed. Force the next
                    // details read even if a new grant kept the count equal.
                    if let Some(credits) = self
                        .write()
                        .state
                        .quotas_mut()
                        .get_mut(id)
                        .and_then(|s| s.quota.as_mut())
                        .and_then(|q| q.reset_credits.as_mut())
                    {
                        credits.details_observed_at = Timestamp::zero();
                    }
                    if self.refresh_account_quota(id).await.is_err() {
                        self.logger
                            .printf("quota refresh after automatic reset credit failed");
                    }
                }
                consumed
            }
            Err(_) => {
                self.logger.printf(
                    "expiring reset credit: spend unconfirmed; retry after a fresh listing",
                );
                false
            }
        }
    }

    /// The worker tracks credit expiry independently of request traffic. An
    /// account whose usage is repeatedly refreshed by placement may never be
    /// due for a background quota poll during the credit's final half hour.
    pub async fn run_expiring_resets(&self, stop: Cancel) {
        let mut retry_at = HashMap::<String, i64>::new();
        loop {
            let now = Timestamp::now().unix();
            retry_at.retain(|_, at| *at > now);
            let (id, wake) = self.next_expiring_reset(now, &retry_at);
            if let Some(id) = id {
                if stop.is_cancelled() {
                    return;
                }
                // A fresh listing can now reveal another expiring credit. A
                // refusal (e.g. nothing_to_reset) gets one retry per minute.
                let pause = if self.spend_expiring_reset(&id, &stop).await {
                    1
                } else {
                    60
                };
                retry_at.insert(id, Timestamp::now().unix() + pause);
            } else if !stop.sleep(wake).await {
                return;
            }
        }
    }

    fn next_expiring_reset(
        &self,
        now: i64,
        retry_at: &HashMap<String, i64>,
    ) -> (Option<String>, Duration) {
        // Recheck for newly added accounts or updated quotas at least twice a
        // minute, and wake at the actual boundary for already known expiries.
        let mut wake = now + 30;
        let mut due = None;
        let inner = self.read();
        if self.settings.auto_spend_expiring_resets && inner.upstream_enabled {
            for item in inner
                .config
                .accounts()
                .iter()
                .filter(|a| a.enabled && super::plan::is_codex_device_auth(a))
            {
                let credits = inner
                    .state
                    .quotas()
                    .get(&item.id)
                    .and_then(|s| s.quota.as_ref())
                    .and_then(|q| q.reset_credits.as_ref());
                let Some(expiry) = credits
                    .filter(|c| c.available_count.unwrap_or_default() > 0)
                    .and_then(|c| c.expires_at)
                    .filter(|end| *end > now)
                else {
                    continue;
                };
                let start = (expiry - minutes(EXPIRING_RESET_MINUTES).num_seconds())
                    .max(*retry_at.get(&item.id).unwrap_or(&0));
                if start <= now {
                    if due.is_none_or(|(prior, _)| expiry < prior) {
                        due = Some((expiry, &item.id));
                    }
                } else {
                    wake = wake.min(start);
                }
            }
        }
        (
            due.map(|(_, id)| id.clone()),
            Duration::from_secs((wake - now) as u64),
        )
    }
}

/// The manual action remains management-only. Unlike the expiry worker, an
/// explicit press authorizes the native picker fallback when its listing fails.
pub async fn handle_reset_credit(app: &App, id: &str, writer: &mut dyn ResponseWriter) {
    let (item, available, identity) = {
        let inner = app.read();
        let Some(item) = inner.account(id).cloned() else {
            write_openai_error(
                writer,
                StatusCode::NOT_FOUND,
                "not_found",
                "account not found",
            );
            return;
        };
        let available = inner
            .state
            .quotas()
            .get(&item.id)
            .and_then(|snapshot| snapshot.quota.as_ref())
            .and_then(|quota| quota.reset_credits.as_ref())
            .and_then(|credits| credits.available_count)
            .unwrap_or_default();
        let identity = reset_identity(&inner, &item);
        (item, available, identity)
    };
    if !super::plan::is_codex_device_auth(&item) {
        write_openai_error(
            writer,
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "reset credits are only available for Codex accounts",
        );
        return;
    }
    if available <= 0 {
        write_openai_error(
            writer,
            StatusCode::CONFLICT,
            "no_reset_credits",
            "this account has no earned reset credits available",
        );
        return;
    }
    let Some(mut pending) = app.reset_attempts.try_begin(identity) else {
        write_openai_error(
            writer,
            StatusCode::CONFLICT,
            "reset_in_progress",
            "a reset credit spend is already in progress for this account",
        );
        return;
    };
    // One deadline covers the sign-in, the listing and the spend, as Go's
    // request context did; the listing and the spend also keep the picker's
    // own shorter timeouts.
    let deadline = tokio::time::Instant::now() + QUOTA_REFRESH_TIMEOUT;
    let Ok(Ok(auth)) = tokio::time::timeout_at(deadline, app.refreshed_codex_auth(&item)).await
    else {
        write_openai_error(
            writer,
            StatusCode::BAD_GATEWAY,
            "account_auth_failed",
            "unable to authenticate this account with upstream",
        );
        return;
    };
    // A retry after a failed attempt resends that attempt, as Codex's "Try
    // again" does; otherwise the credit is the one Codex's picker selects,
    // under a fresh key.
    let retrying = pending.is_some();
    let credit_id = if let Some(attempt) = pending.as_ref() {
        attempt.credit_id.clone()
    } else {
        tokio::time::timeout_at(deadline, app.list_reset_credits(&item.id, &auth))
            .await
            .ok()
            .flatten()
            .as_ref()
            .map(native_reset_credit_choice)
            .unwrap_or_default()
    };
    let outcome = match app
        .spend_reset_attempt(&item.id, &auth, &mut pending, &credit_id, deadline)
        .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            app.logger.printf(&format!(
                "reset credit consume failed for {} (retry={retrying}): {error}",
                item.id
            ));
            write_openai_error(
                writer,
                StatusCode::BAD_GATEWAY,
                "reset_credit_failed",
                &format!(
                    "{error}; trying again resends the same reset, so it cannot spend a second credit"
                ),
            );
            return;
        }
    };
    let (mut message, consumed) = super::quota::reset_credit_outcome_message(&outcome);
    if reset_credit_no_longer_available(&outcome, &credit_id) {
        message = "That reset is no longer available. Refresh to see your current resets.";
    }
    // Refresh regardless of outcome. A successful reset changes the windows
    // the dashboard shows, and a refusal such as already_redeemed means the
    // local snapshot is the stale half of the disagreement.
    let snapshot = match app.refresh_account_quota(&item.id).await {
        Ok(snapshot) => snapshot,
        Err(error) => {
            app.logger.printf(&format!(
                "quota refresh after reset credit failed for {}: {error}",
                item.id
            ));
            super::state::QuotaSnapshot::default()
        }
    };
    let snapshot = super::quota::quota_snapshot_for_display(&snapshot, Timestamp::now());
    write_json(
        writer,
        StatusCode::OK,
        &serde_json::json!({
            "ok": true,
            "accountId": id,
            "outcome": outcome,
            "consumed": consumed,
            "message": message,
            "quota": super::status::to_value(&snapshot.quota),
        }),
    );
}

/// The quota/refresh account action.
pub async fn handle_quota_refresh(app: &App, id: &str, writer: &mut dyn ResponseWriter) {
    let Some(account_id) = app.read().account(id).map(|item| item.id.clone()) else {
        write_openai_error(
            writer,
            StatusCode::NOT_FOUND,
            "not_found",
            "account not found",
        );
        return;
    };
    let snapshot = match app.refresh_account_quota(&account_id).await {
        Ok(snapshot) => super::quota::quota_snapshot_for_display(&snapshot, Timestamp::now()),
        Err(error) => {
            write_openai_error(
                writer,
                StatusCode::BAD_GATEWAY,
                "quota_refresh_failed",
                &error.to_string(),
            );
            return;
        }
    };
    write_json(writer, StatusCode::OK, &{
        // The same fields as a quota refresh answer, so the page reads
        // both the same way.
        let mut body = super::admin_api::quota_refresh_fields(&snapshot);
        body["ok"] = serde_json::json!(true);
        body["accountId"] = serde_json::json!(id);
        body
    });
}

#[cfg(test)]
#[path = "reset_credit_tests.rs"]
mod tests;
