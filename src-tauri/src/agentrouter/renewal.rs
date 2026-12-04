use super::{
    browser_credentials, credential, credential_target, http_api::renew_access_token, read,
    ACCOUNTS_LOCK, AR, TOKEN_RENEWAL_LOCK,
};
use crate::services::skill_repo_tokens::wincred;
use std::{collections::BTreeMap, future::Future, time::Duration};
use tokio::time::Instant;

const RENEW_AFTER_SECONDS: i64 = 2 * 60 * 60;
const CHECK_INTERVAL: Duration = Duration::from_secs(15 * 60);
const ACCOUNT_RENEWAL_INTERVAL: Duration = Duration::from_secs(5 * 60);

struct PendingRenewal {
    old: String,
    replacement: String,
}

pub(crate) fn start() {
    tauri::async_runtime::spawn(async {
        let mut timer = tokio::time::interval(CHECK_INTERVAL);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut pending = BTreeMap::new();
        let mut next_request_at = None;
        loop {
            timer.tick().await;
            let state = match read(AR) {
                Ok(state) => state,
                Err(error) => {
                    log::warn!("AgentRouter 无法检查系统访问令牌: {error}");
                    continue;
                }
            };
            pending.retain(|id, _| state.accounts.contains_key(id));
            for &id in state.accounts.keys() {
                match check_account(id, &mut pending, &mut next_request_at).await {
                    Ok(true) => log::info!("AgentRouter #{id} 已自动更换系统访问令牌"),
                    Ok(false) => {}
                    Err(error) => log::warn!("AgentRouter #{id} 系统访问令牌换签失败: {error}"),
                }
            }
        }
    });
}

fn renewal_due(last_written: i64, now: i64) -> bool {
    now < last_written || now.saturating_sub(last_written) >= RENEW_AFTER_SECONDS
}

async fn wait_for_request_slot(next_request_at: Option<Instant>) {
    if let Some(deadline) = next_request_at {
        tokio::time::sleep_until(deadline).await;
    }
}

async fn renew_with_cooldown(
    request: impl Future<Output = Result<String, String>>,
    next_request_at: &mut Option<Instant>,
) -> Result<String, String> {
    let result = request.await;
    // Failed requests also consume a slot. Keep the cooldown across check rounds.
    *next_request_at = Some(Instant::now() + ACCOUNT_RENEWAL_INTERVAL);
    result
}

async fn check_account(
    id: i64,
    pending: &mut BTreeMap<i64, PendingRenewal>,
    next_request_at: &mut Option<Instant>,
) -> Result<bool, String> {
    let target = credential_target(AR, id);
    let Some((old, last_written)) =
        wincred::read_with_last_written(&target).map_err(|error| error.to_string())?
    else {
        pending.remove(&id);
        return Ok(false);
    };
    if !pending.contains_key(&id) && !renewal_due(last_written, chrono::Utc::now().timestamp()) {
        return Ok(false);
    }
    if !pending.contains_key(&id) {
        // Wait outside the account lock so imports and proxy lookups can continue.
        wait_for_request_slot(*next_request_at).await;
    }

    // Serialize issuance and storage against proxy lookups, reimport, and removal.
    let Ok(_renewal) = TOKEN_RENEWAL_LOCK.try_lock() else {
        return Ok(false);
    };
    let _lock = ACCOUNTS_LOCK.lock().await;
    if !read(AR)?.accounts.contains_key(&id)
        || wincred::read(&target)
            .map_err(|error| error.to_string())?
            .as_deref()
            != Some(old.as_str())
    {
        return Ok(false);
    }
    if pending.get(&id).is_some_and(|renewal| renewal.old != old) {
        pending.remove(&id);
        return Ok(false);
    }
    if let Some(recovery) = browser_credentials(id, None)? {
        if recovery.token != old {
            // A browser-generated token is waiting to be saved; do not rotate the old token.
            return Ok(false);
        }
        browser_credentials(id, Some(None))?;
    }
    if !pending.contains_key(&id) {
        let replacement =
            renew_with_cooldown(renew_access_token(id, &old), next_request_at).await?;
        pending.insert(id, PendingRenewal { old, replacement });
    }

    // Keep the received token for the next pass if Credential Manager is temporarily unavailable.
    // Issuing another token would lose the only valid credential.
    credential(AR, id, Some(Some(&pending[&id].replacement)))?;
    pending.remove(&id);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_credential_age_to_schedule_renewal() {
        let written = 1_800_000_000;
        assert!(!renewal_due(written, written));
        assert!(!renewal_due(written, written + 2 * 60 * 60 - 1));
        assert!(renewal_due(written, written + 2 * 60 * 60));
        assert!(renewal_due(written, written + RENEW_AFTER_SECONDS * 2));
        assert!(renewal_due(written, written - 1));
    }

    #[tokio::test(start_paused = true)]
    async fn consecutive_accounts_wait_five_minutes_after_each_request_finishes() {
        let mut next_request_at = None;
        let started = Instant::now();
        wait_for_request_slot(next_request_at).await;
        assert_eq!(Instant::now(), started);

        renew_with_cooldown(
            async {
                tokio::time::sleep(Duration::from_secs(15)).await;
                Ok("replacement".into())
            },
            &mut next_request_at,
        )
        .await
        .unwrap();
        let completed = Instant::now();
        wait_for_request_slot(next_request_at).await;
        assert_eq!(Instant::now() - completed, Duration::from_secs(5 * 60));

        renew_with_cooldown(
            async { Ok("next-replacement".into()) },
            &mut next_request_at,
        )
        .await
        .unwrap();
        let completed = Instant::now();
        wait_for_request_slot(next_request_at).await;
        assert_eq!(Instant::now() - completed, Duration::from_secs(5 * 60));
    }

    #[tokio::test(start_paused = true)]
    async fn failed_requests_keep_the_cooldown_across_check_rounds() {
        let mut next_request_at = None;
        assert!(
            renew_with_cooldown(async { Err("HTTP 429".into()) }, &mut next_request_at)
                .await
                .is_err()
        );
        let failed = Instant::now();
        tokio::time::sleep(Duration::from_secs(2 * 60)).await;
        wait_for_request_slot(next_request_at).await;
        assert_eq!(Instant::now() - failed, Duration::from_secs(5 * 60));

        // A long idle period already satisfies the cooldown; do not add another delay.
        tokio::time::sleep(CHECK_INTERVAL).await;
        let next_round = Instant::now();
        wait_for_request_slot(next_request_at).await;
        assert_eq!(Instant::now(), next_round);
    }
}
